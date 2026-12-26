//! Agent-facing browser tools. With the default-off `legacy-chromium` feature
//! they are thin wrappers over `ocean_browser::BrowserHandle`; without it the
//! same 19 tool schemas stay registered but every execute returns the
//! structured `browser_host_unavailable` error (see
//! [`browser_host_unavailable`]). This keeps the agent tool contract stable
//! while the Chromium backend is replaced by the OceanWebKit browser host.
//!
//! **Permission contract:** actuation tools (navigate, click, type, key, eval_js,
//! tab open/switch/close, enable-downloads) are permission-gated. Read-only
//! perception/inspect (read_page, screenshot, console, network, scroll), the
//! network capture, the list of downloads and the read-only shell listers are
//! permission-free. The shared browser is also a person's, so there the reads only
//! reach tabs that Ocean opened, switched to, acted on or had as its active one.
//! Starting the capture, which listens to every tab, and the list of downloads,
//! which names the person's own files too, are gated there.
//!
//! **BrowserActivity contract:** every tool that performs a *live browser action*
//! (a CDP round-trip to the running Chrome) emits a `BrowserActivity { active: true }`
//! side-effect so the daemon can drive the side-panel handoff. This includes the
//! read-only-but-live tool `browser_list_tabs` (enumerates tabs over CDP).
//!
//! Four tools are *exempt* because they only touch what is in memory, with no CDP
//! round-trip:
//!   - `browser_captured_requests` and `browser_response_body` (the network capture)
//!   - `browser_downloads` (the list of downloads)
//!   - `browser_enable_downloads` (where those that complete go)
//!
//! **Tab contract:** every tool that acts on a page takes an optional `tab`, an id
//! from `browser_list_tabs`, and otherwise acts on the active tab. The table in
//! `contract_cases` holds for the shared, the private and the leased browser.

#[cfg(feature = "legacy-chromium")]
mod captures;
#[cfg(all(test, feature = "legacy-chromium"))]
mod contract_cases;
#[cfg(any(test, feature = "legacy-chromium"))]
mod delta;
pub mod downloads;
pub mod input;
pub mod inspect;
pub mod nav;
pub mod network;
pub mod perceive;
pub mod remote;
pub mod tabs;

pub use remote::{
    BoxKind, BrowserBox, BrowserLease, DeviceReply, PoolClock, PoolTokenSource,
    RemoteBrowserConfig, RemoteBrowserPool, Takeover, TakeoverRefused, DEFAULT_TAKEOVER_TTL,
};

/// What every browser tool answers while the operator has taken the session's
/// browser computer over. The stable `browser_operator_control` prefix lets
/// agents and surfaces parse it.
pub const BROWSER_OPERATOR_CONTROL: &str = "browser_operator_control: the operator has taken \
     over this session's browser computer. This call did not act on it. Do not retry in a loop: \
     wait, or ask the operator to hand the browser back.";

#[cfg(feature = "legacy-chromium")]
use std::collections::HashMap;
#[cfg(feature = "legacy-chromium")]
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
#[cfg(feature = "legacy-chromium")]
use ocean_browser::{BrowserHandle, LaunchConfig, StartedCapture, TabId};
use serde_json::{json, Value};
#[cfg(feature = "legacy-chromium")]
use tokio::sync::Mutex;
#[cfg(feature = "legacy-chromium")]
use tokio::time::{timeout, Duration, Instant};

use crate::capability::{CapabilityProvider, ProviderHealth, SessionContext, SharedTool};
use crate::types::AgentTool;
#[cfg(feature = "legacy-chromium")]
use crate::types::{AgentToolResult, ToolSideEffect};

/// Structured error every browser tool returns in a build with no browser
/// engine: the legacy Chromium backend is compiled out (default-off
/// `legacy-chromium` feature) and the OceanWebKit browser host is not
/// connected yet. The stable `browser_host_unavailable` prefix lets agents
/// and surfaces parse the condition instead of scraping prose.
#[cfg(not(feature = "legacy-chromium"))]
pub(crate) fn browser_host_unavailable() -> String {
    "browser_host_unavailable: this Ocean build has no browser engine (the \
     legacy Chromium backend is disabled behind the default-off \
     `legacy-chromium` feature) and the OceanWebKit browser host is not \
     connected yet. Report browsing as unavailable to the operator instead of \
     retrying in a loop."
        .to_string()
}

/// How the provider gives each session a browser. Compiled in both build
/// modes so callers need no `#[cfg]`; without a browser engine it is unused.
#[derive(Debug, Clone)]
pub struct BrowserProviderConfig {
    /// Open a visible window. Off by default: browsers run headless and never
    /// steal focus unless the operator opts in.
    pub headful: bool,
    /// Profile to copy into each session's private profile.
    pub seed_profile: Option<PathBuf>,
    /// How many sessions may hold a browser at once (`browser_busy` beyond).
    pub max_sessions: usize,
    /// Close a session's browser after this many seconds without a tool call.
    pub idle_secs: u64,
    /// Where private profiles are created (`None` = the system temp dir).
    pub temp_root: Option<PathBuf>,
    /// Where the files that chats download from private browsers are kept, one
    /// folder for each (`None` = where Chrome puts them).
    pub files_root: Option<PathBuf>,
    /// Unpacked extension to preload. Only forwarded when `headful` is true.
    pub extension_dir: Option<PathBuf>,
    /// Explicit Chrome binary (`None` = auto-detect).
    pub chrome_executable: Option<PathBuf>,
    /// Lease each session's browser from a browser pool instead of launching
    /// one on this machine (`None` = local).
    pub remote: Option<RemoteBrowserConfig>,
    /// Close a session's browser (and give back its lease) this many seconds
    /// after the session's last turn finished, unless a new turn starts first.
    /// In the shared browser only the session's network capture ends then. Ocean has no "session ended" event, so
    /// this is how a finished session stops holding a browser.
    pub release_after_turn_secs: u64,
    /// Local backend only. `Some(dir)` = shared mode: every session drives ONE
    /// visible Chrome on this persistent profile (attached to if it is already
    /// running), it is never idle-closed, and most per-session settings above
    /// are unused. `None` = one private browser per session. Ignored
    /// when `remote` is set: leased browsers are always per session.
    pub shared_profile: Option<PathBuf>,
}

impl BrowserProviderConfig {
    /// True when all sessions share one local browser.
    pub fn is_shared(&self) -> bool {
        self.remote.is_none() && self.shared_profile.is_some()
    }
}

#[cfg(feature = "legacy-chromium")]
impl BrowserProviderConfig {
    /// The pool key a turn's tools are bound to: one fixed key in shared mode,
    /// otherwise the session id (a fresh key for a turn without one).
    fn session_key(&self, session_id: Option<&str>) -> String {
        match session_id {
            _ if self.is_shared() => SHARED_SESSION_KEY.to_string(),
            Some(session_id) => session_id.to_string(),
            None => format!("ephemeral-{}", uuid::Uuid::new_v4()),
        }
    }
}

/// The single pool slot every session uses in shared mode.
#[cfg(feature = "legacy-chromium")]
const SHARED_SESSION_KEY: &str = "shared";

impl Default for BrowserProviderConfig {
    fn default() -> Self {
        Self {
            headful: false,
            seed_profile: None,
            max_sessions: 4,
            idle_secs: 900,
            temp_root: None,
            files_root: None,
            extension_dir: None,
            chrome_executable: None,
            remote: None,
            release_after_turn_secs: 300,
            shared_profile: None,
        }
    }
}

#[cfg(feature = "legacy-chromium")]
const BROWSER_SINGLE_FLIGHT_TIMEOUT: Duration = Duration::from_secs(40);
#[cfg(feature = "legacy-chromium")]
const BROWSER_LIVENESS_TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(feature = "legacy-chromium")]
const BROWSER_LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);

/// How often the background task reaps idle browsers and renews leases.
#[cfg(feature = "legacy-chromium")]
const MAINTENANCE_TICK: Duration = Duration::from_secs(20);
/// A lease that ends within this window is renewed now.
#[cfg(feature = "legacy-chromium")]
const RENEW_WITHIN: Duration = Duration::from_secs(90);

#[cfg(feature = "legacy-chromium")]
#[derive(Clone, Copy)]
struct BrowserDeadlines {
    single_flight: Duration,
    liveness: Duration,
    launch: Duration,
}

#[cfg(feature = "legacy-chromium")]
const BROWSER_DEADLINES: BrowserDeadlines = BrowserDeadlines {
    single_flight: BROWSER_SINGLE_FLIGHT_TIMEOUT,
    liveness: BROWSER_LIVENESS_TIMEOUT,
    launch: BROWSER_LAUNCH_TIMEOUT,
};

#[cfg(feature = "legacy-chromium")]
struct BrowserSlot<H> {
    handle: Option<Arc<H>>,
    /// Completion time of the last successful liveness probe or launch. A
    /// caller that began before this instant can consume that completed flight
    /// without serially probing the same handle again.
    validated_at: Option<Instant>,
}

#[cfg(feature = "legacy-chromium")]
impl<H> Default for BrowserSlot<H> {
    fn default() -> Self {
        Self {
            handle: None,
            validated_at: None,
        }
    }
}

/// Testable single-flight state machine shared by the production browser and
/// deterministic fake handles. The mutex deliberately spans probe + launch so
/// concurrent callers cannot launch duplicate Chrome instances. Every awaited
/// phase is bounded, and cancellation drops the guard/futures without caching a
/// partial launch, leaving the slot retryable.
#[cfg(feature = "legacy-chromium")]
async fn get_or_launch_with<H, IsAlive, IsAliveFuture, Launch, LaunchFuture>(
    slot: &Mutex<BrowserSlot<H>>,
    deadlines: BrowserDeadlines,
    is_alive: IsAlive,
    launch: Launch,
) -> Result<Arc<H>, String>
where
    H: Send + Sync + 'static,
    IsAlive: FnOnce(Arc<H>) -> IsAliveFuture + Send,
    IsAliveFuture: Future<Output = bool> + Send,
    Launch: FnOnce() -> LaunchFuture + Send,
    LaunchFuture: Future<Output = Result<H, String>> + Send,
{
    let requested_at = Instant::now();
    let mut guard = timeout(deadlines.single_flight, slot.lock())
        .await
        .map_err(|_| {
            format!(
                "browser startup single-flight wait timed out after {}ms",
                deadlines.single_flight.as_millis()
            )
        })?;

    if let (Some(handle), Some(validated_at)) = (guard.handle.as_ref().cloned(), guard.validated_at)
    {
        if validated_at >= requested_at {
            return Ok(handle);
        }
    }

    if let Some(handle) = guard.handle.as_ref().cloned() {
        match timeout(deadlines.liveness, is_alive(handle.clone())).await {
            Ok(true) => {
                guard.validated_at = Some(Instant::now());
                return Ok(handle);
            }
            Ok(false) => {
                tracing::warn!("cached browser handle is dead; dropping and re-launching");
            }
            Err(_) => {
                return Err(format!(
                    "browser liveness check timed out after {}ms",
                    deadlines.liveness.as_millis()
                ));
            }
        }
    }

    let launched = timeout(deadlines.launch, launch()).await.map_err(|_| {
        format!(
            "browser launch timed out after {}ms",
            deadlines.launch.as_millis()
        )
    })??;
    let handle = Arc::new(launched);
    guard.handle = Some(handle.clone());
    guard.validated_at = Some(Instant::now());
    Ok(handle)
}

/// What the per-session pool needs from a browser handle. Production uses
/// `ocean_browser::BrowserHandle`; tests use deterministic fakes.
#[cfg(feature = "legacy-chromium")]
#[async_trait]
trait PoolHandle: Send + Sync + 'static {
    async fn is_alive(&self) -> bool;
    /// End the browser: kill its process and delete its private profile.
    async fn close(&self);
    fn profile_dir(&self) -> Option<PathBuf>;
}

#[cfg(feature = "legacy-chromium")]
#[async_trait]
impl PoolHandle for BrowserHandle {
    async fn is_alive(&self) -> bool {
        BrowserHandle::is_alive(self).await
    }
    async fn close(&self) {
        BrowserHandle::close(self).await
    }
    fn profile_dir(&self) -> Option<PathBuf> {
        BrowserHandle::profile_dir(self)
    }
}

/// One session's browser: its single-flight launch state and when a tool last
/// used it.
#[cfg(feature = "legacy-chromium")]
struct SessionSlot<H> {
    flight: Mutex<BrowserSlot<H>>,
    last_used: std::sync::Mutex<Instant>,
    /// When the session's last turn finished; `None` while a turn is running
    /// or before the first one ends.
    turn_ended: std::sync::Mutex<Option<Instant>>,
}

#[cfg(feature = "legacy-chromium")]
impl<H> SessionSlot<H> {
    fn new() -> Self {
        Self {
            flight: Mutex::new(BrowserSlot::default()),
            last_used: std::sync::Mutex::new(Instant::now()),
            turn_ended: std::sync::Mutex::new(None),
        }
    }

    fn set_turn_ended(&self, at: Option<Instant>) {
        *self.turn_ended.lock().unwrap_or_else(|e| e.into_inner()) = at;
    }

    fn turn_ended(&self) -> Option<Instant> {
        *self.turn_ended.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn touch(&self) {
        *self.last_used.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    fn last_used(&self) -> Instant {
        *self.last_used.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Take the browser out of this slot and end it.
    async fn close(&self)
    where
        H: PoolHandle,
    {
        let handle = {
            let mut flight = self.flight.lock().await;
            flight.validated_at = None;
            flight.handle.take()
        };
        if let Some(handle) = handle {
            handle.close().await;
        }
    }
}

/// Browsers keyed by Ocean session id: each session drives its own browser and
/// never sees another session's tabs or cookies. Capacity is capped
/// (`browser_busy`), and a browser unused for `idle` is closed.
#[cfg(feature = "legacy-chromium")]
struct BrowserPool<H> {
    max_sessions: usize,
    idle: Duration,
    /// How long after a session's last turn finished its browser is closed.
    after_turn: Duration,
    deadlines: BrowserDeadlines,
    slots: std::sync::Mutex<HashMap<String, Arc<SessionSlot<H>>>>,
    /// Set when browsers are leased from a browser pool. Closing a session's
    /// browser then also gives its lease back.
    remote: Option<Arc<RemoteBrowserPool>>,
}

/// Frees a session's slot again when its first launch failed, timed out or was
/// cancelled, so a browser that never started does not hold capacity.
#[cfg(feature = "legacy-chromium")]
struct VacateEmptySlot<'a, H> {
    pool: &'a BrowserPool<H>,
    session_id: &'a str,
    slot: &'a Arc<SessionSlot<H>>,
}

#[cfg(feature = "legacy-chromium")]
impl<H> Drop for VacateEmptySlot<'_, H> {
    fn drop(&mut self) {
        let mut slots = self.pool.slots();
        let ours = slots
            .get(self.session_id)
            .is_some_and(|current| Arc::ptr_eq(current, self.slot));
        // Two references = the map and this caller: no peer is waiting on it.
        if ours
            && Arc::strong_count(self.slot) <= 2
            && self
                .slot
                .flight
                .try_lock()
                .is_ok_and(|flight| flight.handle.is_none())
        {
            slots.remove(self.session_id);
        }
    }
}

#[cfg(feature = "legacy-chromium")]
impl<H> BrowserPool<H> {
    fn slots(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<SessionSlot<H>>>> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(feature = "legacy-chromium")]
impl<H: PoolHandle> BrowserPool<H> {
    fn new(
        max_sessions: usize,
        idle: Duration,
        deadlines: BrowserDeadlines,
        remote: Option<Arc<RemoteBrowserPool>>,
    ) -> Self {
        Self {
            max_sessions,
            idle,
            after_turn: Duration::MAX,
            deadlines,
            slots: std::sync::Mutex::new(HashMap::new()),
            remote,
        }
    }

    /// A turn of `session_id` started: its browser is in use again.
    fn turn_started(&self, session_id: &str) {
        if let Some(slot) = self.slots().get(session_id) {
            slot.set_turn_ended(None);
        }
    }

    /// A turn of `session_id` finished, failed or was cancelled. If no new
    /// turn starts within `after_turn`, upkeep closes the session's browser.
    fn turn_finished(&self, session_id: &str) {
        if let Some(slot) = self.slots().get(session_id) {
            slot.set_turn_ended(Some(Instant::now()));
        }
    }

    /// Get this session's browser from wherever the provider is configured to
    /// find one. Local backend: `launch_local`. Remote backend: lease from the
    /// pool, then `connect` to the leased browser; when that fails the call
    /// reports `browser_host_unavailable:` and only uses `launch_local` if
    /// `fallback_local` was switched on.
    async fn get<Connect, ConnectFuture, Launch, LaunchFuture>(
        &self,
        session_id: &str,
        connect: Connect,
        launch_local: Launch,
    ) -> Result<Arc<H>, String>
    where
        Connect: FnOnce(String) -> ConnectFuture + Send,
        ConnectFuture: Future<Output = Result<H, String>> + Send,
        Launch: FnOnce() -> LaunchFuture + Send,
        LaunchFuture: Future<Output = Result<H, String>> + Send,
    {
        let remote = self.remote.clone();
        let operator_control = || {
            self.remote
                .as_ref()
                .is_some_and(|remote| remote.operator_control(session_id))
        };
        if operator_control() {
            return Err(BROWSER_OPERATOR_CONTROL.to_string());
        }
        let session = session_id.to_string();
        let handle = self.acquire(session_id, move || async move {
            let Some(remote) = remote else {
                return launch_local().await;
            };
            let leased = match remote.lease(&session).await {
                Ok(lease) => match connect(lease.cdp_ws_url).await {
                    Ok(handle) => return Ok(handle),
                    Err(error) => {
                        // Never keep a computer this session cannot drive.
                        remote.release(&session).await;
                        Err(format!(
                            "browser_host_unavailable: could not connect to the leased browser: {error}"
                        ))
                    }
                },
                Err(reason) => Err(reason),
            };
            if remote.fallback_local() {
                tracing::warn!("browser pool unavailable; using a local browser (fallback_local)");
                return launch_local().await;
            }
            leased
        })
        .await?;
        // Getting the browser can take a while (waiting for a peer call or a
        // launch). If the operator took over meanwhile, this call must not act.
        if operator_control() {
            return Err(BROWSER_OPERATOR_CONTROL.to_string());
        }
        Ok(handle)
    }

    /// The operator takes over (or refreshes the takeover of) this session's
    /// leased browser. Counts as use, so the browser is not idle when the
    /// takeover ends.
    fn take_over(&self, session_id: &str, refresh_only: bool) -> Result<Takeover, TakeoverRefused> {
        let remote = self.remote.as_ref().ok_or(TakeoverRefused::NoLease)?;
        let takeover = remote.take_over(session_id, refresh_only)?;
        if let Some(slot) = self.slots().get(session_id) {
            slot.touch();
        }
        Ok(takeover)
    }

    /// One pass of background upkeep: close idle browsers, give back leases
    /// that have no browser behind them, renew leases that are about to end,
    /// and drop a browser whose lease the pool has taken back so the session's
    /// next tool call leases a fresh one.
    async fn maintain(&self) {
        self.reap_idle().await;
        let Some(remote) = self.remote.clone() else {
            return;
        };
        for session_id in remote.session_ids() {
            if !self.slots().contains_key(&session_id) {
                // A box the desktop tools are using has no browser attached
                // and is theirs to give back (`maintain_devices`).
                if !remote.desktop_in_use(&session_id) {
                    remote.release(&session_id).await;
                }
                continue;
            }
            if !remote.expires_within(&session_id, RENEW_WITHIN) {
                continue;
            }
            if let Err(reason) = remote.renew(&session_id).await {
                if remote.has_lease(&session_id) {
                    tracing::warn!(%reason, "browser lease renewal failed; retrying next pass");
                } else {
                    tracing::warn!(%reason, "browser pool took a lease back; closing its browser");
                    self.close_session(&session_id).await;
                }
            }
        }
    }

    /// Get this session's browser, launching it on first use. Concurrent calls
    /// in one session share a single bounded launch; different sessions launch
    /// independently.
    async fn acquire<Launch, LaunchFuture>(
        &self,
        session_id: &str,
        launch: Launch,
    ) -> Result<Arc<H>, String>
    where
        Launch: FnOnce() -> LaunchFuture + Send,
        LaunchFuture: Future<Output = Result<H, String>> + Send,
    {
        self.reap_idle().await;
        let mut evicted = false;
        let slot = loop {
            {
                let mut slots = self.slots();
                if let Some(slot) = slots.get(session_id) {
                    break slot.clone();
                }
                if slots.len() < self.max_sessions {
                    let slot = Arc::new(SessionSlot::new());
                    slots.insert(session_id.to_string(), slot.clone());
                    break slot;
                }
            }
            // Full: give this session the browser of the chat that finished
            // longest ago, once. Otherwise keep answering `browser_busy`.
            if evicted || !self.evict_longest_finished().await {
                return Err(format!(
                    "browser_busy: maximum concurrent browser sessions ({}) reached. \
                     Wait for another session to finish browsing, then retry.",
                    self.max_sessions
                ));
            }
            evicted = true;
        };
        slot.touch();
        let _vacate = VacateEmptySlot {
            pool: self,
            session_id,
            slot: &slot,
        };
        get_or_launch_with(
            &slot.flight,
            self.deadlines,
            |handle| async move { handle.is_alive().await },
            launch,
        )
        .await
    }

    /// Close one session's browser, free its slot and give back its lease.
    async fn close_session(&self, session_id: &str) -> bool {
        let slot = self.slots().remove(session_id);
        let had_browser = slot.is_some();
        if let Some(slot) = slot {
            slot.close().await;
        }
        let had_lease = match &self.remote {
            Some(remote) => remote.release(session_id).await,
            None => false,
        };
        had_browser || had_lease
    }

    /// Not while the operator holds the box or the desktop tools are still
    /// using it: closing would release it.
    fn may_close(&self, session_id: &str) -> bool {
        !self.remote.as_ref().is_some_and(|remote| {
            remote.operator_control(session_id) || remote.desktop_in_use(session_id)
        })
    }

    /// Close the browser of the session whose turn ended longest ago, to make
    /// room for a waiting session. Same safety rules as `reap_idle`: never a
    /// session with a running turn (no `turn_ended`), a slot another caller is
    /// using, an operator takeover, or desktop tools in use. Returns whether
    /// one was closed.
    async fn evict_longest_finished(&self) -> bool {
        let victim = {
            let mut slots = self.slots();
            let id = slots
                .iter()
                .filter(|(id, slot)| Arc::strong_count(slot) == 1 && self.may_close(id))
                .filter_map(|(id, slot)| slot.turn_ended().map(|ended| (ended, id)))
                .min_by_key(|(ended, _)| *ended)
                .map(|(_, id)| id.clone());
            id.and_then(|id| slots.remove(&id).map(|slot| (id, slot)))
        };
        let Some((session_id, slot)) = victim else {
            return false;
        };
        slot.close().await;
        if let Some(remote) = &self.remote {
            remote.release(&session_id).await;
        }
        true
    }

    /// Close every browser no tool has used for `idle`, and every browser whose
    /// session finished its last turn `after_turn` ago without starting
    /// another. A slot another caller is acquiring right now is never reaped,
    /// and neither is a browser the operator has taken over.
    async fn reap_idle(&self) -> usize {
        let now = Instant::now();
        let idle: Vec<(String, Arc<SessionSlot<H>>)> = {
            let mut slots = self.slots();
            let expired: Vec<String> = slots
                .iter()
                .filter(|(id, slot)| {
                    Arc::strong_count(slot) == 1
                        && (now.saturating_duration_since(slot.last_used()) >= self.idle
                            || slot.turn_ended().is_some_and(|ended| {
                                now.saturating_duration_since(ended) >= self.after_turn
                            }))
                        && self.may_close(id)
                })
                .map(|(id, _)| id.clone())
                .collect();
            expired
                .into_iter()
                .filter_map(|id| slots.remove(&id).map(|slot| (id, slot)))
                .collect()
        };
        for (session_id, slot) in &idle {
            slot.close().await;
            if let Some(remote) = &self.remote {
                remote.release(session_id).await;
            }
        }
        idle.len()
    }

    async fn shutdown_all(&self) {
        let all: Vec<Arc<SessionSlot<H>>> = self.slots().drain().map(|(_, slot)| slot).collect();
        futures::future::join_all(all.iter().map(|slot| slot.close())).await;
        if let Some(remote) = &self.remote {
            remote.release_all().await;
        }
    }

    async fn session_profile_dir(&self, session_id: &str) -> Option<PathBuf> {
        let slot = self.slots().get(session_id).cloned()?;
        let flight = slot.flight.lock().await;
        flight.handle.as_ref()?.profile_dir()
    }

    /// The most recently used session that has a live profile directory.
    async fn active_session(&self) -> Option<(String, PathBuf)> {
        let mut recent: Vec<(String, Arc<SessionSlot<H>>)> = self
            .slots()
            .iter()
            .map(|(id, slot)| (id.clone(), slot.clone()))
            .collect();
        recent.sort_by_key(|(_, slot)| std::cmp::Reverse(slot.last_used()));
        for (id, slot) in recent {
            let profile = slot
                .flight
                .lock()
                .await
                .handle
                .as_ref()
                .and_then(|handle| handle.profile_dir());
            if let Some(profile) = profile {
                return Some((id, profile));
            }
        }
        None
    }
}

/// State one provider shares with every tool it hands out.
#[cfg(feature = "legacy-chromium")]
struct ProviderInner {
    cfg: BrowserProviderConfig,
    pool: BrowserPool<BrowserHandle>,
    captures: captures::Captures<StartedCapture>,
    maintenance: std::sync::Once,
}

#[cfg(feature = "legacy-chromium")]
impl ProviderInner {
    /// Start the background upkeep task on first use. It holds no strong
    /// reference, so it ends when the provider is dropped.
    fn start_maintenance(self: &Arc<Self>) {
        self.maintenance.call_once(|| {
            let weak = Arc::downgrade(self);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(MAINTENANCE_TICK).await;
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    inner.pool.maintain().await;
                    inner.stop_left_captures().await;
                }
            });
        });
    }

    async fn stop_left_captures(&self) {
        let rest = Duration::from_secs(self.cfg.release_after_turn_secs);
        for capture in self.captures.take_left(rest) {
            capture.stop().await;
        }
    }
}

/// One session's lazily-launched browser. Tools hold this and call
/// `.get().await` only when they actually run — so merely LISTING the browser
/// tools (which happens on every turn) never launches Chrome. Chrome boots on
/// the session's first real browser action and is reused by that session only.
#[cfg(feature = "legacy-chromium")]
#[derive(Clone)]
pub struct LazyBrowser {
    inner: Arc<ProviderInner>,
    session_id: String,
}

#[cfg(feature = "legacy-chromium")]
impl LazyBrowser {
    /// Get-or-launch this session's browser. Called from inside a tool's
    /// execute(). A dead cached handle is dropped and re-launched; when every
    /// slot is taken by other sessions the call fails with `browser_busy:`.
    /// With the remote backend the browser is leased from the pool instead and
    /// a pool failure is reported as `browser_host_unavailable:`.
    pub async fn get(&self) -> Result<Arc<BrowserHandle>, String> {
        self.inner.start_maintenance();
        let cfg = self.inner.cfg.clone();
        let session_id = self.session_id.clone();
        self.inner
            .pool
            .get(
                &self.session_id,
                |cdp_ws_url| async move {
                    BrowserHandle::connect(&cdp_ws_url)
                        .await
                        .map_err(|error| error.to_string())
                },
                move || async move { launch_local(&cfg, &session_id).await },
            )
            .await
    }
}

/// How a local browser is started. Shared mode: a visible Chrome on the
/// persistent shared profile with the extension. Per-session mode: headless
/// unless `headful`, on a private profile that replaces the empty
/// `profile_dir` here, and the extension only when headful.
#[cfg(feature = "legacy-chromium")]
fn local_launch_config(cfg: &BrowserProviderConfig) -> LaunchConfig {
    let shared = cfg.shared_profile.clone().filter(|_| cfg.is_shared());
    let headful = shared.is_some() || cfg.headful;
    LaunchConfig {
        profile_dir: shared.unwrap_or_default(),
        profile_directory: None,
        extension_dir: cfg.extension_dir.clone().filter(|_| headful),
        chrome_executable: cfg.chrome_executable.clone(),
        headless: !headful,
        port: 0,
    }
}

/// Start this machine's browser for one pool slot: attach to or launch the
/// shared Chrome in shared mode, otherwise launch a fresh Chrome on a private
/// per-session profile.
#[cfg(feature = "legacy-chromium")]
async fn launch_local(
    cfg: &BrowserProviderConfig,
    session_id: &str,
) -> Result<BrowserHandle, String> {
    let launch = local_launch_config(cfg);
    if cfg.is_shared() {
        BrowserHandle::launch(launch).await
    } else {
        let files = cfg.files_root.as_deref();
        BrowserHandle::launch_isolated(
            launch,
            cfg.temp_root.clone(),
            cfg.seed_profile.clone(),
            files.map(|root| ocean_browser::chat_folder(root, session_id)),
        )
        .await
    }
    .map_err(|error| format!("could not start browser: {error}"))
}

/// Dependency injected into every browser tool of one session. Holds a LAZY
/// browser — listing tools never launches Chrome; the first tool that runs
/// in the session does.
#[cfg(feature = "legacy-chromium")]
#[derive(Clone)]
pub struct BrowserToolCtx {
    pub lazy: LazyBrowser,
    /// The chat that these tools work for. All chats share one `lazy` in shared mode.
    chat: Option<String>,
    /// The model's context window in tokens; sizes page reads.
    pub context_window: Option<u32>,
}

#[cfg(feature = "legacy-chromium")]
impl BrowserToolCtx {
    /// The browser for a tool that acts on a page: on the tab that `args` names,
    /// or on the active one.
    async fn page(&self, args: &Value) -> Result<BrowserHandle, String> {
        let browser = self.lazy.get().await?;
        match given(args, "tab") {
            Some(tab) => browser
                .tab(&TabId(tab.to_string()))
                .await
                .map_err(|error| error.to_string()),
            None => Ok(BrowserHandle::clone(&browser)),
        }
    }

    /// The same for a tool that asks for no permission. In the shared browser the
    /// tabs that Ocean never used are a person's own.
    async fn page_to_read(&self, args: &Value) -> Result<BrowserHandle, String> {
        if let (true, Some(tab)) = (self.is_shared(), given(args, "tab")) {
            if !self.lazy.get().await?.has_driven(&TabId(tab.to_string())) {
                return Err(format!(
                    "tab {tab} is not one that Ocean has used, and a person uses this \
                     browser too; browser_switch_tab asks for permission to go there"
                ));
            }
        }
        self.page(args).await
    }

    fn is_shared(&self) -> bool {
        self.lazy.inner.cfg.is_shared()
    }
}

/// An optional text argument. Models fill one that they do not need with "".
#[cfg(feature = "legacy-chromium")]
fn given<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    let value = args.get(name).and_then(Value::as_str);
    value.filter(|value| !value.trim().is_empty())
}

/// The parameter that every tool that acts on a page has.
fn tab_parameter() -> Value {
    json!({ "type": "string", "description": "Tab id from browser_list_tabs (default: the active tab)" })
}

/// Stub context for builds without a browser engine: the tools keep their
/// schemas registered (stable prompt/tool contract) and return
/// `browser_host_unavailable` on execute.
#[cfg(not(feature = "legacy-chromium"))]
#[derive(Clone)]
pub struct BrowserToolCtx;

#[cfg(not(feature = "legacy-chromium"))]
impl BrowserToolCtx {
    fn is_shared(&self) -> bool {
        false
    }
}

/// Build a text result that also flags browser activity for the handoff.
#[cfg(feature = "legacy-chromium")]
fn active_result(text: impl Into<String>) -> AgentToolResult {
    let mut r = AgentToolResult::text(text);
    r.side_effects
        .push(ToolSideEffect::BrowserActivity { active: true });
    r
}

/// Construct the full browser tool suite bound to a live handle.
pub fn browser_tools(ctx: BrowserToolCtx) -> Vec<Arc<dyn AgentTool>> {
    vec![
        Arc::new(nav::BrowserNavigateTool { ctx: ctx.clone() }),
        Arc::new(perceive::BrowserReadPageTool { ctx: ctx.clone() }),
        Arc::new(perceive::BrowserScreenshotTool { ctx: ctx.clone() }),
        Arc::new(input::BrowserClickTool { ctx: ctx.clone() }),
        Arc::new(input::BrowserTypeTool { ctx: ctx.clone() }),
        Arc::new(input::BrowserKeyTool { ctx: ctx.clone() }),
        Arc::new(input::BrowserScrollTool { ctx: ctx.clone() }),
        Arc::new(inspect::BrowserEvalJsTool { ctx: ctx.clone() }),
        Arc::new(inspect::BrowserConsoleTool { ctx: ctx.clone() }),
        Arc::new(inspect::BrowserNetworkTool { ctx: ctx.clone() }),
        // Shell layer — tab control (the Layer-3 jump).
        Arc::new(tabs::BrowserListTabsTool { ctx: ctx.clone() }),
        Arc::new(tabs::BrowserOpenTabTool { ctx: ctx.clone() }),
        Arc::new(tabs::BrowserSwitchTabTool { ctx: ctx.clone() }),
        Arc::new(tabs::BrowserCloseTabTool { ctx: ctx.clone() }),
        // Network capture — the scraping unlock (read real response bodies).
        Arc::new(network::BrowserCaptureNetworkTool { ctx: ctx.clone() }),
        Arc::new(network::BrowserCapturedRequestsTool { ctx: ctx.clone() }),
        Arc::new(network::BrowserResponseBodyTool { ctx: ctx.clone() }),
        // Downloads — file flows into the agent's hands (Layer 3).
        Arc::new(downloads::BrowserEnableDownloadsTool { ctx: ctx.clone() }),
        Arc::new(downloads::BrowserDownloadsTool { ctx }),
    ]
}

/// Capability provider that advertises the browser tools WITHOUT launching
/// Chrome. Every Ocean session gets its own browser: tools are bound to the
/// session id and Chrome boots on that session's first actual browser action.
/// Listing tools (which happens on every single turn) is therefore free — a
/// "what's 2+2" turn never starts a browser.
#[cfg(feature = "legacy-chromium")]
pub struct BrowserProvider {
    inner: Arc<ProviderInner>,
}

/// Stub provider for builds without a browser engine: advertises the SAME 19
/// tool schemas so prompts and tool contracts stay stable across build modes,
/// but never launches anything — each tool returns the structured
/// `browser_host_unavailable` error on execute.
#[cfg(not(feature = "legacy-chromium"))]
pub struct BrowserProvider {
    /// Kept so leases made through [`BrowserProvider::remote_pool`] are listed
    /// and released; this build's tools never lease.
    remote: Option<Arc<RemoteBrowserPool>>,
}

impl std::fmt::Debug for BrowserProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserProvider").finish_non_exhaustive()
    }
}

impl BrowserProvider {
    /// One entry per browser leased from the pool, with where to watch it.
    /// Always empty for the local backend.
    pub fn boxes(&self) -> Vec<BrowserBox> {
        self.remote_pool()
            .map(|remote| remote.boxes())
            .unwrap_or_default()
    }

    /// The operator hands `session_id`'s browser back to the agent. False when
    /// the session has no leased browser.
    pub fn release_takeover(&self, session_id: &str) -> bool {
        self.remote_pool()
            .is_some_and(|remote| remote.release_takeover(session_id))
    }

    /// Shared-mode constructor: one visible Chrome on `profile_dir` for every
    /// session, as before per-session browsers existed. Use
    /// [`Self::with_config`] for per-session or leased browsers.
    pub fn new(
        profile_dir: PathBuf,
        _profile_directory: Option<String>,
        extension_dir: Option<PathBuf>,
        chrome_executable: Option<PathBuf>,
    ) -> Self {
        Self::with_config(BrowserProviderConfig {
            extension_dir,
            chrome_executable,
            shared_profile: Some(profile_dir),
            ..BrowserProviderConfig::default()
        })
    }
}

#[cfg(feature = "legacy-chromium")]
impl BrowserProvider {
    pub fn with_config(cfg: BrowserProviderConfig) -> Self {
        let mut pool = BrowserPool::new(
            cfg.max_sessions,
            // The shared browser is the operator's own window: never idle-closed.
            if cfg.is_shared() {
                Duration::MAX
            } else {
                Duration::from_secs(cfg.idle_secs)
            },
            BROWSER_DEADLINES,
            cfg.remote.clone().map(RemoteBrowserPool::new).map(Arc::new),
        );
        if !cfg.is_shared() {
            pool.after_turn = Duration::from_secs(cfg.release_after_turn_secs);
        }
        Self {
            inner: Arc::new(ProviderInner {
                cfg,
                pool,
                captures: captures::Captures::default(),
                maintenance: std::sync::Once::new(),
            }),
        }
    }

    /// The browser-pool client, when the remote backend is configured.
    pub fn remote_pool(&self) -> Option<Arc<RemoteBrowserPool>> {
        self.inner.pool.remote.clone()
    }

    /// The operator takes over (or refreshes the takeover of) `session_id`'s
    /// leased browser. Until the returned takeover's end time every browser
    /// tool call that starts in that session answers
    /// [`BROWSER_OPERATOR_CONTROL`] without acting, and so does one that was
    /// still waiting for the browser; an action already running in the browser
    /// (a navigation in flight) finishes. The lease keeps being renewed.
    /// `refresh_only` extends a running takeover and never starts one.
    pub fn take_over(
        &self,
        session_id: &str,
        refresh_only: bool,
    ) -> Result<Takeover, TakeoverRefused> {
        self.inner.pool.take_over(session_id, refresh_only)
    }

    /// A turn of `session_id` started (see [`Self::turn_finished`]).
    pub fn turn_started(&self, session_id: &str) {
        self.inner.pool.turn_started(session_id);
        self.inner.captures.turn_started(session_id);
        if let Some(remote) = &self.inner.pool.remote {
            remote.device_turn_started(session_id);
        }
    }

    /// Whether a browser is attached to `session_id`'s leased computer.
    pub fn session_has_browser(&self, session_id: &str) -> bool {
        self.inner.pool.slots().contains_key(session_id)
    }

    /// A turn of `session_id` finished, failed or was cancelled. Ocean has no
    /// "session ended" event, so this is the release signal: unless another
    /// turn starts within `release_after_turn_secs`, the next upkeep pass closes the
    /// session's browser and gives its lease back. The shared browser stays, and only a
    /// network capture that the session began ends.
    pub fn turn_finished(&self, session_id: &str) {
        self.inner.pool.turn_finished(session_id);
        self.inner.captures.turn_finished(session_id);
        if let Some(remote) = &self.inner.pool.remote {
            remote.device_turn_finished(session_id);
        }
    }

    /// True when every session shares one local browser.
    pub fn is_shared(&self) -> bool {
        self.inner.cfg.is_shared()
    }

    /// Close one session's browser (killing Chrome and deleting its private
    /// profile) and free its slot. False when the session had none. In shared
    /// mode no session owns the browser, so nothing is closed.
    pub async fn close_session(&self, session_id: &str) -> bool {
        !self.inner.cfg.is_shared() && self.inner.pool.close_session(session_id).await
    }

    /// Close every browser idle longer than `idle_secs`; returns how many.
    pub async fn reap_idle(&self) -> usize {
        self.inner.pool.reap_idle().await
    }

    /// Close every session's browser, delete every private profile and give
    /// every lease back. The shared browser is left running, so the operator's
    /// window and its logins outlive a daemon restart and are attached to again.
    pub async fn shutdown_all(&self) {
        if !self.inner.cfg.is_shared() {
            self.inner.pool.shutdown_all().await
        }
    }

    /// The live private profile directory of `session_id`'s browser.
    pub async fn session_profile_dir(&self, session_id: &str) -> Option<PathBuf> {
        self.inner.pool.session_profile_dir(session_id).await
    }

    /// The most recently used session with a live browser, as
    /// `(session_id, profile_dir)`.
    pub async fn active_session(&self) -> Option<(String, PathBuf)> {
        self.inner.pool.active_session().await
    }
}

/// With no browser engine there is nothing to close or look up; the methods
/// exist so downstream crates need no `#[cfg]`.
#[cfg(not(feature = "legacy-chromium"))]
impl BrowserProvider {
    pub fn with_config(cfg: BrowserProviderConfig) -> Self {
        Self {
            remote: cfg.remote.map(RemoteBrowserPool::new).map(Arc::new),
        }
    }

    /// The browser-pool client, when the remote backend is configured.
    pub fn remote_pool(&self) -> Option<Arc<RemoteBrowserPool>> {
        self.remote.clone()
    }

    /// Record an operator takeover of `session_id`'s lease (see the
    /// `legacy-chromium` build; this build's tools drive no browser).
    pub fn take_over(
        &self,
        session_id: &str,
        refresh_only: bool,
    ) -> Result<Takeover, TakeoverRefused> {
        self.remote
            .as_ref()
            .ok_or(TakeoverRefused::NoLease)?
            .take_over(session_id, refresh_only)
    }

    /// A turn of `session_id` started. No browser engine here; the device
    /// tools' boxes (desktop and phone) still follow the turn.
    pub fn turn_started(&self, session_id: &str) {
        if let Some(remote) = &self.remote {
            remote.device_turn_started(session_id);
        }
    }

    /// A turn of `session_id` ended: its device boxes are given back unless
    /// another turn starts within `release_after_turn_secs`.
    pub fn turn_finished(&self, session_id: &str) {
        if let Some(remote) = &self.remote {
            remote.device_turn_finished(session_id);
        }
    }

    /// This build attaches no browser to a leased computer.
    pub fn session_has_browser(&self, _session_id: &str) -> bool {
        false
    }

    /// This build drives no local browser, shared or otherwise.
    pub fn is_shared(&self) -> bool {
        false
    }

    pub async fn close_session(&self, session_id: &str) -> bool {
        match &self.remote {
            Some(remote) => remote.release(session_id).await,
            None => false,
        }
    }

    pub async fn reap_idle(&self) -> usize {
        0
    }

    pub async fn shutdown_all(&self) {
        if let Some(remote) = &self.remote {
            remote.release_all().await;
        }
    }

    pub async fn session_profile_dir(&self, _session_id: &str) -> Option<PathBuf> {
        None
    }

    pub async fn active_session(&self) -> Option<(String, PathBuf)> {
        None
    }
}

#[cfg(feature = "legacy-chromium")]
#[async_trait]
impl CapabilityProvider for BrowserProvider {
    fn id(&self) -> &str {
        "browser"
    }

    async fn tools(&self, ctx: &SessionContext) -> Vec<SharedTool> {
        // No launch here — just bind the tools to this session's lazy browser
        // (the one shared browser in shared mode).
        let session_id = self.inner.cfg.session_key(ctx.session_id.as_deref());
        browser_tools(BrowserToolCtx {
            lazy: LazyBrowser {
                inner: self.inner.clone(),
                session_id,
            },
            chat: ctx.session_id.clone(),
            context_window: ctx.context_window,
        })
    }

    async fn health(&self) -> ProviderHealth {
        ProviderHealth::Ready
    }
}

#[cfg(not(feature = "legacy-chromium"))]
#[async_trait]
impl CapabilityProvider for BrowserProvider {
    fn id(&self) -> &str {
        "browser"
    }

    async fn tools(&self, _ctx: &SessionContext) -> Vec<SharedTool> {
        browser_tools(BrowserToolCtx)
    }

    async fn health(&self) -> ProviderHealth {
        ProviderHealth::Unavailable
    }

    fn omit_when_unavailable(&self) -> bool {
        true
    }
}

#[cfg(all(test, feature = "legacy-chromium"))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::oneshot;

    #[derive(Debug)]
    struct FakeHandle {
        id: usize,
        alive: bool,
    }

    impl FakeHandle {
        fn new(id: usize, alive: bool) -> Self {
            Self { id, alive }
        }
    }

    #[derive(Clone)]
    struct LaunchCounters {
        attempts: Arc<AtomicUsize>,
        active: Arc<AtomicUsize>,
        dropped: Arc<AtomicUsize>,
    }

    impl LaunchCounters {
        fn new() -> Self {
            Self {
                attempts: Arc::new(AtomicUsize::new(0)),
                active: Arc::new(AtomicUsize::new(0)),
                dropped: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    struct LaunchLease {
        counters: LaunchCounters,
    }

    impl LaunchLease {
        fn new(counters: LaunchCounters) -> Self {
            counters.active.fetch_add(1, Ordering::SeqCst);
            Self { counters }
        }
    }

    impl Drop for LaunchLease {
        fn drop(&mut self) {
            self.counters.active.fetch_sub(1, Ordering::SeqCst);
            self.counters.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn test_deadlines() -> BrowserDeadlines {
        BrowserDeadlines {
            single_flight: Duration::from_secs(1),
            liveness: Duration::from_millis(100),
            launch: Duration::from_millis(250),
        }
    }

    fn fake_slot(handle: Option<Arc<FakeHandle>>) -> Mutex<BrowserSlot<FakeHandle>> {
        Mutex::new(BrowserSlot {
            handle,
            validated_at: None,
        })
    }

    #[tokio::test]
    async fn lazy_browser_healthy_handle_skips_launch() {
        let existing = Arc::new(FakeHandle::new(7, true));
        let slot = fake_slot(Some(existing.clone()));
        let launches = Arc::new(AtomicUsize::new(0));
        let launch_count = launches.clone();

        let returned = get_or_launch_with(
            &slot,
            test_deadlines(),
            |handle| async move { handle.alive },
            move || async move {
                launch_count.fetch_add(1, Ordering::SeqCst);
                Ok(FakeHandle::new(8, true))
            },
        )
        .await
        .expect("healthy cached handle should be reused");

        assert!(Arc::ptr_eq(&returned, &existing));
        assert_eq!(launches.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn lazy_browser_dead_handle_launches_once_and_replaces_cache() {
        let existing = Arc::new(FakeHandle::new(1, false));
        let slot = fake_slot(Some(existing));
        let launches = Arc::new(AtomicUsize::new(0));
        let launch_count = launches.clone();

        let returned = get_or_launch_with(
            &slot,
            test_deadlines(),
            |handle| async move { handle.alive },
            move || async move {
                launch_count.fetch_add(1, Ordering::SeqCst);
                Ok(FakeHandle::new(2, true))
            },
        )
        .await
        .expect("dead handle should be replaced");

        assert_eq!(returned.id, 2);
        assert_eq!(launches.load(Ordering::SeqCst), 1);
        let cached = slot
            .lock()
            .await
            .handle
            .as_ref()
            .cloned()
            .expect("cache filled");
        assert!(Arc::ptr_eq(&returned, &cached));
    }

    #[tokio::test]
    async fn lazy_browser_concurrent_callers_observe_exactly_one_launch() {
        let slot = Arc::new(fake_slot(None));
        let launches = Arc::new(AtomicUsize::new(0));
        let mut callers = Vec::new();

        for _ in 0..8 {
            let slot = slot.clone();
            let launches = launches.clone();
            callers.push(tokio::spawn(async move {
                get_or_launch_with(
                    &slot,
                    test_deadlines(),
                    |handle: Arc<FakeHandle>| async move { handle.alive },
                    move || async move {
                        let id = launches.fetch_add(1, Ordering::SeqCst) + 1;
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        Ok(FakeHandle::new(id, true))
                    },
                )
                .await
            }));
        }

        for caller in callers {
            let handle = caller
                .await
                .expect("caller task did not panic")
                .expect("caller got shared handle");
            assert_eq!(handle.id, 1);
        }
        assert_eq!(launches.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn lazy_browser_waiters_consume_completed_flight_without_serial_reprobe() {
        let slot = Arc::new(fake_slot(None));
        let mut held = slot.lock().await;
        let liveness_checks = Arc::new(AtomicUsize::new(0));
        let launches = Arc::new(AtomicUsize::new(0));
        let mut callers = Vec::new();

        for _ in 0..8 {
            let slot = slot.clone();
            let liveness_checks = liveness_checks.clone();
            let launches = launches.clone();
            callers.push(tokio::spawn(async move {
                get_or_launch_with(
                    &slot,
                    BrowserDeadlines {
                        single_flight: Duration::from_millis(200),
                        liveness: Duration::from_millis(100),
                        launch: Duration::from_millis(150),
                    },
                    move |_handle: Arc<FakeHandle>| async move {
                        liveness_checks.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        true
                    },
                    move || async move {
                        launches.fetch_add(1, Ordering::SeqCst);
                        Ok(FakeHandle::new(99, true))
                    },
                )
                .await
            }));
        }

        // All callers record their request time before blocking on this held
        // flight. Publish its successful result near their waiter deadline.
        tokio::time::sleep(Duration::from_millis(120)).await;
        held.handle = Some(Arc::new(FakeHandle::new(42, true)));
        held.validated_at = Some(Instant::now());
        drop(held);

        for caller in callers {
            let handle = timeout(Duration::from_millis(80), caller)
                .await
                .expect("completed-flight waiter returned promptly")
                .expect("waiter task did not panic")
                .expect("waiter consumed completed flight");
            assert_eq!(handle.id, 42);
        }
        assert_eq!(liveness_checks.load(Ordering::SeqCst), 0);
        assert_eq!(launches.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn lazy_browser_stalled_single_flight_wait_is_bounded() {
        let slot = fake_slot(None);
        let held = slot.lock().await;
        let launches = Arc::new(AtomicUsize::new(0));
        let launch_count = launches.clone();
        let deadlines = BrowserDeadlines {
            single_flight: Duration::from_millis(40),
            ..test_deadlines()
        };

        let error = get_or_launch_with(
            &slot,
            deadlines,
            |handle: Arc<FakeHandle>| async move { handle.alive },
            move || async move {
                launch_count.fetch_add(1, Ordering::SeqCst);
                Ok(FakeHandle::new(3, true))
            },
        )
        .await
        .expect_err("stalled single-flight owner must hit the waiter deadline");

        assert!(error.contains("single-flight wait timed out"), "{error}");
        assert_eq!(launches.load(Ordering::SeqCst), 0);
        drop(held);
    }

    #[tokio::test]
    async fn lazy_browser_stalled_liveness_is_bounded_and_preserves_cache() {
        let existing = Arc::new(FakeHandle::new(3, true));
        let slot = fake_slot(Some(existing.clone()));
        let launches = Arc::new(AtomicUsize::new(0));
        let launch_count = launches.clone();
        let deadlines = BrowserDeadlines {
            liveness: Duration::from_millis(40),
            ..test_deadlines()
        };

        let error = get_or_launch_with(
            &slot,
            deadlines,
            |_handle| async move {
                std::future::pending::<()>().await;
                true
            },
            move || async move {
                launch_count.fetch_add(1, Ordering::SeqCst);
                Ok(FakeHandle::new(4, true))
            },
        )
        .await
        .expect_err("stalled liveness must hit its deadline");

        assert!(error.contains("liveness check timed out"), "{error}");
        assert_eq!(launches.load(Ordering::SeqCst), 0);
        let cached = slot
            .lock()
            .await
            .handle
            .as_ref()
            .cloned()
            .expect("cache kept");
        assert!(Arc::ptr_eq(&cached, &existing));

        let retry = get_or_launch_with(
            &slot,
            test_deadlines(),
            |handle| async move { handle.alive },
            || async move { Ok(FakeHandle::new(5, true)) },
        )
        .await
        .expect("state remains retryable after liveness timeout");
        assert!(Arc::ptr_eq(&retry, &existing));
    }

    #[tokio::test]
    async fn lazy_browser_stalled_launch_is_bounded_dropped_and_retryable() {
        let slot = fake_slot(None);
        let counters = LaunchCounters::new();
        let launch_counters = counters.clone();
        let deadlines = BrowserDeadlines {
            launch: Duration::from_millis(40),
            ..test_deadlines()
        };

        let error = get_or_launch_with(
            &slot,
            deadlines,
            |handle: Arc<FakeHandle>| async move { handle.alive },
            move || async move {
                launch_counters.attempts.fetch_add(1, Ordering::SeqCst);
                let _lease = LaunchLease::new(launch_counters);
                std::future::pending::<()>().await;
                Ok(FakeHandle::new(6, true))
            },
        )
        .await
        .expect_err("stalled launch must hit its deadline");

        assert!(error.contains("launch timed out"), "{error}");
        assert_eq!(counters.attempts.load(Ordering::SeqCst), 1);
        assert_eq!(counters.active.load(Ordering::SeqCst), 0);
        assert_eq!(counters.dropped.load(Ordering::SeqCst), 1);
        assert!(
            slot.lock().await.handle.is_none(),
            "partial launch was not cached"
        );

        let retry_counters = counters.clone();
        let retry = get_or_launch_with(
            &slot,
            test_deadlines(),
            |handle: Arc<FakeHandle>| async move { handle.alive },
            move || async move {
                retry_counters.attempts.fetch_add(1, Ordering::SeqCst);
                Ok(FakeHandle::new(7, true))
            },
        )
        .await
        .expect("launch state remains retryable after timeout");
        assert_eq!(retry.id, 7);
        assert_eq!(counters.attempts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn lazy_browser_cancelled_launch_drops_inflight_work_and_unlocks_retry() {
        let slot = Arc::new(fake_slot(None));
        let counters = LaunchCounters::new();
        let (started_tx, started_rx) = oneshot::channel();
        let task_slot = slot.clone();
        let task_counters = counters.clone();

        let task = tokio::spawn(async move {
            get_or_launch_with(
                &task_slot,
                BrowserDeadlines {
                    launch: Duration::from_millis(500),
                    ..test_deadlines()
                },
                |handle: Arc<FakeHandle>| async move { handle.alive },
                move || async move {
                    task_counters.attempts.fetch_add(1, Ordering::SeqCst);
                    let _lease = LaunchLease::new(task_counters);
                    let _ = started_tx.send(());
                    std::future::pending::<()>().await;
                    Ok(FakeHandle::new(8, true))
                },
            )
            .await
        });

        timeout(Duration::from_secs(1), started_rx)
            .await
            .expect("launch started before test deadline")
            .expect("launch start sender was not dropped");
        task.abort();
        let join = timeout(Duration::from_secs(1), task)
            .await
            .expect("cancelled caller joins before outer deadline")
            .expect_err("cancelled caller must abort");
        assert!(join.is_cancelled());
        assert_eq!(counters.active.load(Ordering::SeqCst), 0);
        assert_eq!(counters.dropped.load(Ordering::SeqCst), 1);
        assert!(
            slot.lock().await.handle.is_none(),
            "cancelled launch was not cached"
        );

        let retry_counters = counters.clone();
        let retry = get_or_launch_with(
            &slot,
            test_deadlines(),
            |handle: Arc<FakeHandle>| async move { handle.alive },
            move || async move {
                retry_counters.attempts.fetch_add(1, Ordering::SeqCst);
                Ok(FakeHandle::new(9, true))
            },
        )
        .await
        .expect("mutex and cache remain retryable after cancellation");
        assert_eq!(retry.id, 9);
        assert_eq!(counters.attempts.load(Ordering::SeqCst), 2);
    }
}

/// Per-session pool behaviour, proven with fake handles (no Chrome).
#[cfg(all(test, feature = "legacy-chromium"))]
mod pool_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct PoolFake {
        id: usize,
        closes: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl PoolHandle for PoolFake {
        async fn is_alive(&self) -> bool {
            true
        }
        async fn close(&self) {
            self.closes.fetch_add(1, Ordering::SeqCst);
        }
        fn profile_dir(&self) -> Option<PathBuf> {
            Some(PathBuf::from(format!("profile-{}", self.id)))
        }
    }

    struct Harness {
        pool: BrowserPool<PoolFake>,
        launches: Arc<AtomicUsize>,
        closes: Arc<AtomicUsize>,
    }

    impl Harness {
        fn new(max_sessions: usize) -> Self {
            Self {
                pool: BrowserPool::new(
                    max_sessions,
                    Duration::from_secs(900),
                    BrowserDeadlines {
                        single_flight: Duration::from_secs(1),
                        liveness: Duration::from_millis(100),
                        launch: Duration::from_millis(250),
                    },
                    None,
                ),
                launches: Arc::new(AtomicUsize::new(0)),
                closes: Arc::new(AtomicUsize::new(0)),
            }
        }

        async fn get(&self, session: &str) -> Result<Arc<PoolFake>, String> {
            let launches = self.launches.clone();
            let closes = self.closes.clone();
            self.pool
                .acquire(session, move || async move {
                    let id = launches.fetch_add(1, Ordering::SeqCst) + 1;
                    Ok(PoolFake { id, closes })
                })
                .await
        }

        fn sessions(&self) -> usize {
            self.pool.slots().len()
        }
    }

    #[tokio::test]
    async fn sessions_are_isolated_and_a_session_reuses_its_browser() {
        let h = Harness::new(4);
        let a1 = h.get("session-a").await.unwrap();
        let b1 = h.get("session-b").await.unwrap();
        let a2 = h.get("session-a").await.unwrap();

        assert!(Arc::ptr_eq(&a1, &a2), "one session keeps one browser");
        assert!(!Arc::ptr_eq(&a1, &b1), "sessions never share a browser");
        assert_eq!(h.launches.load(Ordering::SeqCst), 2);
        assert_eq!(
            h.pool.session_profile_dir("session-b").await,
            Some(PathBuf::from("profile-2"))
        );
        assert_eq!(h.pool.session_profile_dir("unknown").await, None);
        assert_eq!(
            h.pool.active_session().await,
            Some(("session-a".to_string(), PathBuf::from("profile-1")))
        );
    }

    #[tokio::test]
    async fn full_pool_answers_browser_busy_until_a_session_closes() {
        let h = Harness::new(2);
        h.get("a").await.unwrap();
        h.get("b").await.unwrap();

        let busy = h.get("c").await.err().expect("third session is refused");
        assert!(
            busy.starts_with("browser_busy: maximum concurrent browser sessions (2) reached"),
            "{busy}"
        );
        assert_eq!(h.launches.load(Ordering::SeqCst), 2, "no launch when busy");
        h.get("a").await.expect("a session already in still works");

        assert!(h.pool.close_session("a").await);
        assert!(!h.pool.close_session("a").await, "already closed");
        assert_eq!(h.closes.load(Ordering::SeqCst), 1);
        h.get("c").await.expect("closing a session frees capacity");
    }

    #[tokio::test]
    async fn full_pool_gives_the_longest_finished_chat_s_browser_to_a_waiting_one() {
        let h = Harness::new(2);
        h.get("a").await.unwrap();
        h.get("b").await.unwrap();
        h.get("c").await.err().expect("both working: still busy");
        h.pool.turn_finished("b");
        h.pool.turn_finished("a");

        h.get("c")
            .await
            .expect("a finished chat's computer is freed");
        assert_eq!(h.closes.load(Ordering::SeqCst), 1);
        // b finished first, so b went; a kept its computer.
        assert!(h.pool.slots().contains_key("a") && !h.pool.slots().contains_key("b"));
        assert_eq!(h.sessions(), 2);
    }

    #[tokio::test]
    async fn full_pool_of_working_chats_stays_browser_busy() {
        let h = Harness::new(2);
        h.get("a").await.unwrap();
        h.get("b").await.unwrap();
        h.pool.turn_started("a");
        h.pool.turn_finished("b");
        h.pool.turn_started("b");

        let busy = h.get("c").await.err().expect("all working");
        assert!(busy.starts_with("browser_busy:"), "{busy}");
        assert_eq!(h.closes.load(Ordering::SeqCst), 0);
        assert_eq!(h.sessions(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn idle_sessions_are_reaped_and_free_capacity() {
        let h = Harness::new(1);
        h.get("old").await.unwrap();
        tokio::time::advance(Duration::from_secs(899)).await;
        assert_eq!(h.pool.reap_idle().await, 0, "not idle long enough yet");
        assert!(h
            .get("new")
            .await
            .err()
            .unwrap()
            .starts_with("browser_busy:"));

        tokio::time::advance(Duration::from_secs(1)).await;
        // The next session's first call reaps before it checks capacity.
        h.get("new").await.expect("idle session was reaped");
        assert_eq!(h.closes.load(Ordering::SeqCst), 1);
        assert_eq!(h.sessions(), 1);

        tokio::time::advance(Duration::from_secs(900)).await;
        assert_eq!(h.pool.reap_idle().await, 1);
        assert_eq!(h.closes.load(Ordering::SeqCst), 2);
        assert_eq!(h.sessions(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_tool_call_keeps_its_session_from_idling_out() {
        let h = Harness::new(2);
        h.get("busy").await.unwrap();
        tokio::time::advance(Duration::from_secs(600)).await;
        h.get("busy").await.unwrap();
        tokio::time::advance(Duration::from_secs(600)).await;
        assert_eq!(h.pool.reap_idle().await, 0);
        assert_eq!(h.launches.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn shutdown_closes_every_browser_and_clears_the_pool() {
        let h = Harness::new(4);
        h.get("a").await.unwrap();
        h.get("b").await.unwrap();
        h.get("c").await.unwrap();
        h.pool.shutdown_all().await;
        assert_eq!(h.closes.load(Ordering::SeqCst), 3);
        assert_eq!(h.sessions(), 0);
        assert_eq!(h.pool.active_session().await, None);
    }

    #[tokio::test]
    async fn failed_or_timed_out_first_launch_frees_the_slot() {
        let h = Harness::new(1);
        let failed = h
            .pool
            .acquire("a", || async {
                Err::<PoolFake, _>("no chrome".to_string())
            })
            .await
            .err()
            .unwrap();
        assert_eq!(failed, "no chrome");
        assert_eq!(h.sessions(), 0, "a failed launch holds no capacity");

        let stalled = h
            .pool
            .acquire("a", || async {
                std::future::pending::<()>().await;
                Err::<PoolFake, _>(String::new())
            })
            .await
            .err()
            .unwrap();
        assert!(stalled.contains("launch timed out"), "{stalled}");
        assert_eq!(h.sessions(), 0, "a timed-out launch holds no capacity");
        h.get("b")
            .await
            .expect("capacity is free for another session");
    }

    #[tokio::test]
    async fn cancelled_first_launch_frees_the_slot() {
        let h = Arc::new(Harness::new(1));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let task_h = h.clone();
        let task = tokio::spawn(async move {
            task_h
                .pool
                .acquire("a", move || async move {
                    let _ = started_tx.send(());
                    std::future::pending::<()>().await;
                    Err::<PoolFake, _>(String::new())
                })
                .await
                .map(|_| ())
        });
        started_rx.await.expect("launch started");
        assert_eq!(h.sessions(), 1);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(h.sessions(), 0, "a cancelled launch holds no capacity");
        h.get("b")
            .await
            .expect("capacity is free for another session");
    }

    #[tokio::test]
    async fn concurrent_calls_in_one_session_share_one_launch() {
        let h = Arc::new(Harness::new(4));
        let mut calls = Vec::new();
        for _ in 0..8 {
            let h = h.clone();
            calls.push(tokio::spawn(async move {
                let launches = h.launches.clone();
                let closes = h.closes.clone();
                h.pool
                    .acquire("a", move || async move {
                        let id = launches.fetch_add(1, Ordering::SeqCst) + 1;
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        Ok(PoolFake { id, closes })
                    })
                    .await
                    .map(|handle| handle.id)
            }));
        }
        for call in calls {
            assert_eq!(call.await.unwrap().unwrap(), 1);
        }
        assert_eq!(h.launches.load(Ordering::SeqCst), 1);
    }

    fn shared_cfg() -> BrowserProviderConfig {
        BrowserProviderConfig {
            shared_profile: Some(PathBuf::from("state/chrome-profile")),
            extension_dir: Some(PathBuf::from("state/chrome-extension")),
            ..BrowserProviderConfig::default()
        }
    }

    #[tokio::test]
    async fn shared_mode_gives_two_sessions_the_same_browser() {
        let cfg = shared_cfg();
        assert!(cfg.is_shared());
        let (a, b) = (cfg.session_key(Some("a")), cfg.session_key(Some("b")));
        assert_eq!(a, b, "every session uses the one shared slot");
        assert_eq!(a, cfg.session_key(None));

        // One key means one browser, however many sessions and whatever the cap.
        let h = Harness::new(1);
        let first = h.get(&a).await.unwrap();
        let second = h.get(&b).await.unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(h.launches.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn shared_mode_launches_a_visible_chrome_on_the_shared_profile() {
        let launch = local_launch_config(&shared_cfg());
        assert_eq!(launch.profile_dir, PathBuf::from("state/chrome-profile"));
        assert!(!launch.headless, "shared mode is a visible window");
        assert_eq!(
            launch.extension_dir,
            Some(PathBuf::from("state/chrome-extension"))
        );
        assert_eq!(launch.port, 0);
    }

    #[test]
    fn per_session_mode_isolates_sessions_and_is_headless() {
        let cfg = BrowserProviderConfig {
            extension_dir: Some(PathBuf::from("state/chrome-extension")),
            ..BrowserProviderConfig::default()
        };
        assert!(!cfg.is_shared());
        assert_eq!(cfg.session_key(Some("a")), "a");
        assert_ne!(cfg.session_key(Some("a")), cfg.session_key(Some("b")));
        assert_ne!(cfg.session_key(None), cfg.session_key(None));

        let launch = local_launch_config(&cfg);
        assert!(launch.headless);
        assert_eq!(launch.profile_dir, PathBuf::new(), "private profile");
        assert_eq!(launch.extension_dir, None, "no extension when headless");

        let headful = local_launch_config(&BrowserProviderConfig {
            headful: true,
            ..cfg
        });
        assert!(!headful.headless);
        assert!(headful.extension_dir.is_some());
    }

    #[test]
    fn remote_backend_is_per_session_whatever_the_local_mode() {
        let cfg = BrowserProviderConfig {
            remote: Some(remote::mock::config("http://pool.test")),
            ..shared_cfg()
        };
        assert!(!cfg.is_shared());
        assert_eq!(cfg.session_key(Some("a")), "a");
        assert_ne!(cfg.session_key(Some("a")), cfg.session_key(Some("b")));
        // The local fallback of a remote session is private too.
        let launch = local_launch_config(&cfg);
        assert!(launch.headless);
        assert_eq!(launch.profile_dir, PathBuf::new());
    }

    #[tokio::test]
    async fn shared_mode_lists_lazily_and_never_closes_the_shared_browser() {
        let provider =
            BrowserProvider::new(PathBuf::from("state/chrome-profile"), None, None, None);
        assert!(provider.inner.cfg.is_shared());
        for session in [Some("a"), Some("b"), None] {
            let ctx = SessionContext {
                session_id: session.map(str::to_string),
                ..SessionContext::default()
            };
            assert_eq!(provider.tools(&ctx).await.len(), 19);
        }
        assert!(provider.inner.pool.slots().is_empty(), "listing is lazy");
        assert_eq!(provider.inner.pool.idle, Duration::MAX, "never idle-closed");
        assert_eq!(
            provider.inner.pool.after_turn,
            Duration::MAX,
            "a finished turn never closes the shared browser"
        );
        let captures = &provider.inner.captures;
        captures.begun(Some("a"), StartedCapture::default());
        provider.turn_finished("a");
        provider.turn_started("a");
        assert!(captures.take_left(Duration::ZERO).is_empty(), "it works");
        provider.turn_finished("a");
        assert_eq!(captures.take_left(Duration::ZERO).len(), 1);
        assert!(provider.is_shared());
        assert!(!provider.close_session(SHARED_SESSION_KEY).await);
        provider.shutdown_all().await;
        assert!(provider.boxes().is_empty());
    }

    #[tokio::test]
    async fn listing_tools_binds_sessions_without_launching() {
        let provider = BrowserProvider::with_config(BrowserProviderConfig::default());
        for session in [Some("a"), Some("b"), None] {
            let ctx = SessionContext {
                session_id: session.map(str::to_string),
                ..SessionContext::default()
            };
            assert_eq!(provider.tools(&ctx).await.len(), 19);
        }
        assert!(provider.inner.pool.slots().is_empty(), "listing is lazy");
        assert_eq!(provider.active_session().await, None);
        assert!(!provider.close_session("a").await);
        assert_eq!(provider.reap_idle().await, 0);
        provider.shutdown_all().await;
    }
}

/// Remote backend behaviour against a scripted pool. Handles are fakes: the
/// lease, renew, release and error paths run for real over HTTP, but no
/// browser is launched or connected.
#[cfg(all(test, feature = "legacy-chromium"))]
mod remote_pool_tests {
    use super::remote::mock::{error_json, lease_json, MockPool};
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fake {
        source: String,
        closes: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl PoolHandle for Fake {
        async fn is_alive(&self) -> bool {
            true
        }
        async fn close(&self) {
            self.closes.fetch_add(1, Ordering::SeqCst);
        }
        fn profile_dir(&self) -> Option<PathBuf> {
            None
        }
    }

    struct Harness {
        pool: BrowserPool<Fake>,
        closes: Arc<AtomicUsize>,
        connect_ok: bool,
    }

    impl Harness {
        fn new(cfg: RemoteBrowserConfig) -> Self {
            Self {
                pool: BrowserPool::new(
                    4,
                    Duration::from_secs(900),
                    BrowserDeadlines {
                        single_flight: Duration::from_secs(5),
                        liveness: Duration::from_secs(1),
                        launch: Duration::from_secs(5),
                    },
                    Some(Arc::new(RemoteBrowserPool::new(cfg))),
                ),
                closes: Arc::new(AtomicUsize::new(0)),
                connect_ok: true,
            }
        }

        /// The handle's `source` says where the browser came from: the leased
        /// CDP URL, or `local`.
        async fn get(&self, session: &str) -> Result<Arc<Fake>, String> {
            let connect_ok = self.connect_ok;
            let (remote_closes, local_closes) = (self.closes.clone(), self.closes.clone());
            self.pool
                .get(
                    session,
                    move |cdp_ws_url| async move {
                        if !connect_ok {
                            return Err("websocket refused".to_string());
                        }
                        Ok(Fake {
                            source: cdp_ws_url,
                            closes: remote_closes,
                        })
                    },
                    move || async move {
                        Ok(Fake {
                            source: "local".to_string(),
                            closes: local_closes,
                        })
                    },
                )
                .await
        }

        fn remote(&self) -> Arc<RemoteBrowserPool> {
            self.pool.remote.clone().unwrap()
        }
    }

    #[tokio::test]
    async fn first_tool_call_leases_and_session_end_releases() {
        let pool = MockPool::healthy().await;
        let h = Harness::new(pool.config());

        let a = h.get("a").await.unwrap();
        assert_eq!(a.source, "ws://127.0.0.1:1/devtools/browser/1");
        let again = h.get("a").await.unwrap();
        assert!(Arc::ptr_eq(&a, &again), "one lease per session");
        let b = h.get("b").await.unwrap();
        assert_eq!(b.source, "ws://127.0.0.1:1/devtools/browser/2");
        assert_eq!(pool.calls(), ["POST /sessions", "POST /sessions"]);
        assert_eq!(h.remote().boxes().len(), 2);

        assert!(h.pool.close_session("a").await);
        assert_eq!(h.closes.load(Ordering::SeqCst), 1);
        assert_eq!(pool.calls().last().unwrap(), "DELETE /sessions/a");
        assert_eq!(h.remote().boxes().len(), 1);

        h.pool.shutdown_all().await;
        assert_eq!(pool.calls().last().unwrap(), "DELETE /sessions/b");
        assert!(h.remote().boxes().is_empty());
        assert!(h.pool.slots().is_empty());
    }

    #[tokio::test]
    async fn pool_down_is_browser_host_unavailable_with_no_local_fallback() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let h = Harness::new(remote::mock::config(&url));

        let error = h.get("a").await.err().unwrap();
        assert_eq!(
            error,
            "browser_host_unavailable: could not connect to the browser pool"
        );
        assert!(h.pool.slots().is_empty(), "a refused session holds no slot");
    }

    #[tokio::test]
    async fn pool_refusal_reaches_the_tool_with_the_pool_reason() {
        let pool = MockPool::start(|_| (507, error_json("disk_low", "host disk is full"))).await;
        let h = Harness::new(pool.config());
        let error = h.get("a").await.err().unwrap();
        assert_eq!(
            error,
            "browser_host_unavailable: the browser pool refused (507 disk_low): host disk is full"
        );
    }

    #[tokio::test]
    async fn fallback_local_is_used_only_when_switched_on() {
        let pool = MockPool::start(|_| (503, error_json("pool_full", "none free"))).await;
        let mut cfg = pool.config();
        cfg.fallback_local = true;
        let h = Harness::new(cfg);
        let handle = h.get("a").await.unwrap();
        assert_eq!(handle.source, "local");
        assert!(h.remote().boxes().is_empty());
    }

    #[tokio::test]
    async fn lease_that_cannot_be_connected_is_given_back() {
        let pool = MockPool::healthy().await;
        let mut h = Harness::new(pool.config());
        h.connect_ok = false;
        let error = h.get("a").await.err().unwrap();
        assert_eq!(
            error,
            "browser_host_unavailable: could not connect to the leased browser: websocket refused"
        );
        assert_eq!(pool.calls(), ["POST /sessions", "DELETE /sessions/a"]);
        assert!(h.remote().boxes().is_empty());
        assert!(h.pool.slots().is_empty());
    }

    #[tokio::test]
    async fn idle_session_gives_its_lease_back() {
        let pool = MockPool::healthy().await;
        let mut h = Harness::new(pool.config());
        h.pool.idle = Duration::from_millis(20);
        h.get("a").await.unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        h.pool.maintain().await;
        assert_eq!(pool.calls(), ["POST /sessions", "DELETE /sessions/a"]);
        assert_eq!(h.closes.load(Ordering::SeqCst), 1);
        assert!(h.pool.slots().is_empty());
    }

    #[tokio::test]
    async fn upkeep_renews_only_leases_that_are_about_to_end() {
        let pool = MockPool::start(|request| {
            let mut lease = lease_json(1);
            if request.body["session_id"] == "ending" {
                lease["expires_at"] =
                    json!((chrono::Utc::now() + chrono::Duration::seconds(30)).to_rfc3339());
            }
            (200, lease)
        })
        .await;
        let h = Harness::new(pool.config());
        h.get("ending").await.unwrap();
        h.get("fresh").await.unwrap();

        h.pool.maintain().await;
        h.pool.maintain().await;
        assert_eq!(
            pool.calls(),
            [
                "POST /sessions",
                "POST /sessions",
                // Renewed once; the renewed lease then has ten minutes left.
                "POST /sessions/ending/renew",
            ]
        );
        assert_eq!(h.closes.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn upkeep_closes_a_browser_whose_lease_the_pool_took_back() {
        let pool = MockPool::start(|request| {
            if request.path.ends_with("/renew") {
                return (404, error_json("unknown_session", "expired"));
            }
            let mut lease = lease_json(1);
            lease["expires_at"] = json!(chrono::Utc::now().to_rfc3339());
            (201, lease)
        })
        .await;
        let h = Harness::new(pool.config());
        h.get("a").await.unwrap();

        h.pool.maintain().await;
        assert_eq!(h.closes.load(Ordering::SeqCst), 1, "dead browser is closed");
        assert!(h.pool.slots().is_empty());
        assert!(h.remote().boxes().is_empty());

        h.get("a").await.expect("the next tool call leases again");
        assert_eq!(
            pool.calls(),
            ["POST /sessions", "POST /sessions/a/renew", "POST /sessions"]
        );
    }

    /// The issue's end-to-end check with a real browser: a headless Chrome
    /// stands in for the pool's computer, the mock pool leases its DevTools
    /// URL, and a real `browser_navigate` tool call drives it.
    #[tokio::test]
    #[ignore = "launches a real headless Chrome; set OCEAN_TEST_CHROME to its binary"]
    async fn browser_tools_drive_the_leased_browser_and_release_it() {
        let chrome = std::env::var_os("OCEAN_TEST_CHROME").expect("OCEAN_TEST_CHROME is set");
        let pool_browser = BrowserHandle::launch_isolated(
            LaunchConfig {
                profile_dir: PathBuf::new(),
                profile_directory: None,
                extension_dir: None,
                chrome_executable: Some(PathBuf::from(chrome)),
                headless: true,
                port: 0,
            },
            None,
            None,
            None,
        )
        .await
        .expect("headless Chrome starts");
        let profile = pool_browser.profile_dir().expect("isolated profile");
        assert!(profile.is_dir());
        let cdp_ws_url = pool_browser.websocket_address().to_string();
        let pool = MockPool::start(move |_| {
            let mut lease = lease_json(1);
            lease["cdp_ws_url"] = json!(cdp_ws_url);
            (201, lease)
        })
        .await;

        let provider = BrowserProvider::with_config(BrowserProviderConfig {
            remote: Some(pool.config()),
            ..BrowserProviderConfig::default()
        });
        let ctx = SessionContext {
            session_id: Some("s1".to_string()),
            ..SessionContext::default()
        };
        let tools = provider.tools(&ctx).await;
        let navigate = tools
            .iter()
            .find(|tool| tool.name() == "browser_navigate")
            .unwrap();
        let result = navigate
            .execute(
                "call-1",
                json!({"url": "data:text/html,<title>leased computer</title>"}),
            )
            .await
            .expect("navigate runs against the leased browser");
        assert!(
            format!("{:?}", result.content).contains("leased computer"),
            "{:?}",
            result.content
        );
        assert_eq!(provider.boxes().len(), 1);

        assert!(provider.close_session("s1").await);
        assert_eq!(pool.calls(), ["POST /sessions", "DELETE /sessions/s1"]);
        assert!(provider.boxes().is_empty());
        assert!(
            pool_browser.is_alive().await,
            "releasing a lease closes our connection, not the pool's browser"
        );

        pool_browser.close().await;
        assert!(!profile.exists(), "closing removes the private profile");
    }

    #[tokio::test]
    async fn operator_takeover_blocks_tools_keeps_the_lease_and_lapses() {
        let pool = MockPool::start(|_| {
            let mut lease = lease_json(1);
            // Always about to end, so every upkeep pass renews.
            lease["expires_at"] = json!(chrono::Utc::now().to_rfc3339());
            (200, lease)
        })
        .await;
        let now = Arc::new(std::sync::Mutex::new(chrono::Utc::now()));
        let read = now.clone();
        let mut h = Harness::new(pool.config());
        h.pool.remote = Some(Arc::new(
            RemoteBrowserPool::new(pool.config())
                .with_clock(Arc::new(move || *read.lock().unwrap())),
        ));
        h.pool.idle = Duration::from_millis(20);

        assert_eq!(
            h.pool.take_over("a", false).unwrap_err(),
            TakeoverRefused::NoLease,
            "nothing leased yet"
        );
        let browser = h.get("a").await.unwrap();
        assert!(h.pool.take_over("a", false).is_ok());

        let blocked = h.get("a").await.err().unwrap();
        assert!(
            blocked.starts_with("browser_operator_control:"),
            "{blocked}"
        );
        assert_eq!(blocked, BROWSER_OPERATOR_CONTROL);
        assert!(h.get("b").await.is_ok(), "other sessions are not affected");

        // Idle for longer than the idle limit, but under the operator: the
        // browser stays and its lease is renewed, never released.
        tokio::time::sleep(Duration::from_millis(40)).await;
        h.pool.close_session("b").await;
        let before = pool.calls().len();
        h.pool.maintain().await;
        assert_eq!(pool.calls()[before..], ["POST /sessions/a/renew"]);
        assert_eq!(h.closes.load(Ordering::SeqCst), 1, "only b was closed");

        // The operator refreshes, then goes away. 120s later the takeover is
        // over without anyone releasing it, and the tool call just works.
        assert!(h.pool.take_over("a", false).is_ok());
        *now.lock().unwrap() += chrono::Duration::seconds(119);
        assert!(h.get("a").await.is_err(), "still inside the takeover");
        *now.lock().unwrap() += chrono::Duration::seconds(1);
        let after = h.get("a").await.expect("lapsed takeover frees the agent");
        assert!(Arc::ptr_eq(&browser, &after), "same browser, same lease");
        assert!(!h.remote().boxes()[0].operator_control);
    }

    #[tokio::test]
    async fn takeover_during_the_wait_for_the_browser_stops_the_call() {
        let pool = MockPool::healthy().await;
        let h = Arc::new(Harness::new(pool.config()));
        h.get("a").await.unwrap();

        // Hold the session's single-flight lock, as a peer call or a launch
        // would, so the next call passes the first check and then waits.
        let slot = h.pool.slots().get("a").cloned().unwrap();
        let held = slot.flight.lock().await;
        let caller = {
            let h = h.clone();
            tokio::spawn(async move { h.get("a").await.map(|_| ()) })
        };
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!caller.is_finished(), "the call is waiting for the browser");
        h.pool.take_over("a", false).unwrap();
        drop(held);

        let blocked = caller.await.unwrap().expect_err("must not act");
        assert_eq!(blocked, BROWSER_OPERATOR_CONTROL);
    }

    #[tokio::test]
    async fn finished_session_gives_its_browser_back_after_the_turn_window() {
        let pool = MockPool::healthy().await;
        let mut h = Harness::new(pool.config());
        h.pool.after_turn = Duration::from_millis(40);

        h.pool.turn_started("a");
        h.get("a").await.unwrap();
        h.get("b").await.unwrap();
        // Mid-turn: however long the turn runs, nothing is released.
        tokio::time::sleep(Duration::from_millis(60)).await;
        h.pool.maintain().await;
        assert_eq!(h.pool.slots().len(), 2);

        // a's turn ends and a new one starts in time: still kept.
        h.pool.turn_finished("a");
        tokio::time::sleep(Duration::from_millis(20)).await;
        h.pool.turn_started("a");
        tokio::time::sleep(Duration::from_millis(40)).await;
        h.pool.maintain().await;
        assert_eq!(h.pool.slots().len(), 2, "a new turn keeps the browser");

        // a's last turn ends and nothing follows: released. b never finished
        // a turn and stays.
        h.pool.turn_finished("a");
        tokio::time::sleep(Duration::from_millis(60)).await;
        h.pool.maintain().await;
        assert_eq!(pool.calls().last().unwrap(), "DELETE /sessions/a");
        assert_eq!(h.closes.load(Ordering::SeqCst), 1);
        assert!(h.pool.slots().contains_key("b") && !h.pool.slots().contains_key("a"));
        assert_eq!(h.remote().boxes().len(), 1);

        // The session comes back later: it simply leases again.
        h.get("a").await.expect("leases a fresh browser");
    }

    #[tokio::test]
    async fn operator_takeover_outlasts_the_turn_window() {
        let pool = MockPool::healthy().await;
        let mut h = Harness::new(pool.config());
        h.pool.after_turn = Duration::from_millis(20);
        h.get("a").await.unwrap();
        h.pool.turn_finished("a");
        h.pool.take_over("a", false).unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        h.pool.maintain().await;
        assert!(
            h.pool.slots().contains_key("a"),
            "not released under the operator"
        );
        h.remote().release_takeover("a");
        h.pool.maintain().await;
        assert!(h.pool.slots().is_empty(), "released once handed back");
    }

    #[tokio::test]
    async fn a_taken_over_computer_is_never_given_to_a_waiting_chat() {
        let pool = MockPool::healthy().await;
        let mut h = Harness::new(pool.config());
        h.pool.max_sessions = 1;
        h.get("a").await.unwrap();
        h.pool.turn_finished("a");
        h.pool.take_over("a", false).unwrap();

        let busy = h.get("b").await.err().expect("the operator's box stays");
        assert!(busy.starts_with("browser_busy:"), "{busy}");
        assert_eq!(h.closes.load(Ordering::SeqCst), 0);
        assert!(h.pool.slots().contains_key("a"));
        assert!(!pool.calls().iter().any(|call| call.starts_with("DELETE")));

        h.remote().release_takeover("a");
        h.get("b").await.expect("freed once handed back");
        assert_eq!(h.closes.load(Ordering::SeqCst), 1);
        assert!(pool.calls().iter().any(|call| call == "DELETE /sessions/a"));
    }

    #[tokio::test]
    async fn operator_handing_back_lets_tools_run_again() {
        let pool = MockPool::healthy().await;
        let h = Harness::new(pool.config());
        h.get("a").await.unwrap();
        h.pool.take_over("a", false).unwrap();
        assert!(h.get("a").await.is_err());
        assert!(h.remote().release_takeover("a"));
        h.get("a").await.expect("tools run again");
        assert_eq!(pool.calls(), ["POST /sessions"], "no extra pool calls");
    }

    #[tokio::test]
    async fn upkeep_gives_back_a_lease_with_no_browser_behind_it() {
        let pool = MockPool::healthy().await;
        let h = Harness::new(pool.config());
        // A lease whose launch never finished: recorded, but no slot.
        h.remote().lease("orphan").await.unwrap();
        h.pool.maintain().await;
        assert_eq!(pool.calls(), ["POST /sessions", "DELETE /sessions/orphan"]);
        assert!(h.remote().boxes().is_empty());
    }

    #[tokio::test]
    async fn a_box_the_desktop_tools_are_using_is_not_taken_from_them() {
        let pool = MockPool::healthy().await;
        let mut h = Harness::new(pool.config());
        h.pool.idle = Duration::from_millis(20);
        let desktop = |session: &'static str| {
            let remote = h.remote();
            async move {
                remote
                    .device_action(BoxKind::Desktop, session, "screen_size", &json!({}), false)
                    .await
                    .unwrap();
            }
        };
        // "desk" has no browser attached at all; "both" has an idle browser.
        desktop("desk").await;
        h.get("both").await.unwrap();
        desktop("both").await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        h.pool.maintain().await;
        assert_eq!(h.remote().boxes().len(), 2, "both leases are kept");
        assert_eq!(h.closes.load(Ordering::SeqCst), 0, "the browser is kept");
        assert!(!pool.calls().iter().any(|call| call.starts_with("DELETE")));

        // Once the desktop tools have gone idle the boxes are given back:
        // the bare one by device upkeep, the other by the browser's own reap.
        let has_browser = |session: &str| h.pool.slots().contains_key(session);
        h.remote()
            .maintain_devices(Duration::ZERO, Duration::MAX, has_browser)
            .await;
        h.pool.maintain().await;
        assert!(h.remote().boxes().is_empty());
        assert_eq!(h.closes.load(Ordering::SeqCst), 1);
    }
}

/// Contract shared by both build modes.
#[cfg(test)]
mod contract_tests {
    use super::*;

    #[test]
    fn provider_config_defaults_are_headless_capped_and_unseeded() {
        let cfg = BrowserProviderConfig::default();
        assert!(!cfg.headful);
        assert_eq!(cfg.max_sessions, 4);
        assert_eq!(cfg.idle_secs, 900);
        assert_eq!(cfg.seed_profile, None);
        assert_eq!(cfg.temp_root, None);
    }

    #[tokio::test]
    async fn provider_lists_the_same_19_tool_names_in_every_build() {
        let provider = BrowserProvider::new(PathBuf::from("unused"), None, None, None);
        let mut names: Vec<String> = provider
            .tools(&SessionContext::default())
            .await
            .iter()
            .map(|tool| tool.name().to_string())
            .collect();
        names.sort_unstable();
        let mut expected = vec![
            "browser_navigate",
            "browser_read_page",
            "browser_screenshot",
            "browser_click",
            "browser_type",
            "browser_key",
            "browser_scroll",
            "browser_eval_js",
            "browser_console",
            "browser_network",
            "browser_list_tabs",
            "browser_open_tab",
            "browser_switch_tab",
            "browser_close_tab",
            "browser_capture_network",
            "browser_captured_requests",
            "browser_response_body",
            "browser_enable_downloads",
            "browser_downloads",
        ];
        expected.sort_unstable();
        assert_eq!(names, expected, "browser tool contract drifted");
    }
}

/// Stub-mode contract tests: with no browser engine compiled in, the 19 tool
/// schemas stay registered byte-identical and every execute returns the
/// structured `browser_host_unavailable` error instead of launching anything.
#[cfg(all(test, not(feature = "legacy-chromium")))]
mod stub_tests {
    use super::*;
    use serde_json::json;

    const EXPECTED_TOOLS: &[&str] = &[
        "browser_navigate",
        "browser_read_page",
        "browser_screenshot",
        "browser_click",
        "browser_type",
        "browser_key",
        "browser_scroll",
        "browser_eval_js",
        "browser_console",
        "browser_network",
        "browser_list_tabs",
        "browser_open_tab",
        "browser_switch_tab",
        "browser_close_tab",
        "browser_capture_network",
        "browser_captured_requests",
        "browser_response_body",
        "browser_enable_downloads",
        "browser_downloads",
    ];

    #[tokio::test]
    async fn stub_registers_same_19_tool_schemas() {
        let tools = browser_tools(BrowserToolCtx);
        let mut names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
        names.sort_unstable();
        let mut expected = EXPECTED_TOOLS.to_vec();
        expected.sort_unstable();
        assert_eq!(names, expected, "browser tool contract drifted");
        for tool in &tools {
            let schema = tool.parameters();
            assert_eq!(
                schema.get("type").and_then(|t| t.as_str()),
                Some("object"),
                "{} schema must stay an object",
                tool.name()
            );
            assert!(
                !tool.description().is_empty(),
                "{} keeps a description",
                tool.name()
            );
        }
    }

    #[tokio::test]
    async fn stub_execute_returns_structured_unavailable_error() {
        for tool in browser_tools(BrowserToolCtx) {
            let err = tool
                .execute("test-call", json!({}))
                .await
                .expect_err(&format!(
                    "{} must not execute without an engine",
                    tool.name()
                ));
            assert!(
                err.starts_with("browser_host_unavailable"),
                "{} returned an unstructured error: {err}",
                tool.name()
            );
        }
    }

    #[tokio::test]
    async fn stub_provider_reports_unavailable_health() {
        let provider = BrowserProvider::new(PathBuf::from("/unused"), None, None, None);
        assert_eq!(provider.health().await, ProviderHealth::Unavailable);
        assert_eq!(provider.id(), "browser");
    }
}
