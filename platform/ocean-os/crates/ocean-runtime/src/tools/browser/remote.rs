//! Client for the browser pool: a small HTTP service that hands each Ocean
//! session its own disposable computer (a container running Chromium with a
//! DevTools endpoint and a VNC view).
//!
//! This module is plain HTTP and compiles in every build. It leases, renews
//! and releases; it never starts or probes a browser. Driving the leased
//! browser over CDP is the `legacy-chromium` backend's job (see `mod.rs`).
//!
//! Wire contract (every request carries `Authorization: Bearer <token>`):
//! - `POST /sessions {"session_id","seed_profile"?,"headful"?}` → `201` lease
//! - `POST /sessions/{id}/renew` → `200` lease
//! - `DELETE /sessions/{id}` → `200`
//! - `GET /health` → `200` JSON
//! - lease = `{"cdp_ws_url","vnc_url","vnc_view_url","expires_at"}` with
//!   `expires_at` an RFC 3339 UTC time
//! - errors = `{"error":"<code>","message":"<text>"}` (flat)
//!
//! `cdp_ws_url` is opaque: it may point through a gateway path, so it is
//! passed to the CDP client exactly as the pool sent it.
//!
//! Every failure a tool can see starts with `browser_host_unavailable:` and
//! says why, so agents and surfaces can parse it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

mod devices;
pub use devices::{BoxKind, DeviceReply};

/// Starting a lease boots a container, so it gets longer than the other calls.
const LEASE_TIMEOUT: Duration = Duration::from_secs(20);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Upper bound for giving every lease back at shutdown.
const RELEASE_ALL_TIMEOUT: Duration = Duration::from_secs(5);
/// The pool's own error text is shown to the agent, so it is kept short.
const MAX_POOL_MESSAGE_CHARS: usize = 200;

/// Looks up the pool bearer token each time it is needed, so rotating the
/// token needs no daemon restart.
pub type PoolTokenSource = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Where the pool is and how to talk to it.
#[derive(Clone)]
pub struct RemoteBrowserConfig {
    /// Pool base URL, for example `http://pool-host:7790`.
    pub pool_url: String,
    pub token: PoolTokenSource,
    /// Use a local browser when the pool cannot give one. Off by default: a
    /// pool outage is reported, never silently moved onto this machine.
    pub fallback_local: bool,
    /// Profile on the pool host to copy into each leased browser.
    pub seed_profile: Option<String>,
    /// How long one operator takeover lasts unless it is refreshed.
    pub takeover_ttl: Duration,
}

/// Default lifetime of an operator takeover that is not refreshed.
pub const DEFAULT_TAKEOVER_TTL: Duration = Duration::from_secs(120);

/// Reads the current time; replaceable so tests can move the clock.
pub type PoolClock = Arc<dyn Fn() -> chrono::DateTime<chrono::Utc> + Send + Sync>;

impl std::fmt::Debug for RemoteBrowserConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The token source is never printed.
        f.debug_struct("RemoteBrowserConfig")
            .field("pool_url", &self.pool_url)
            .field("fallback_local", &self.fallback_local)
            .field("seed_profile", &self.seed_profile)
            .field("takeover_ttl", &self.takeover_ttl)
            .finish_non_exhaustive()
    }
}

/// One session's leased browser, as the pool describes it.
///
/// Its URLs are capabilities (whoever holds one can drive or watch the
/// browser), so `Debug` never prints them.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct BrowserLease {
    pub cdp_ws_url: String,
    pub vnc_url: String,
    pub vnc_view_url: String,
    /// RFC 3339 UTC time after which the pool takes the browser back.
    pub expires_at: String,
}

/// A leased browser as the operator sees it: where to watch it and whether
/// the operator has taken it over.
///
/// It carries the watch link only. The control link is handed out by
/// [`RemoteBrowserPool::take_over`] alone, so serializing a box can never leak
/// it; `Debug` prints no link at all.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct BrowserBox {
    /// A session's desktop computer or its phone.
    pub kind: BoxKind,
    pub session_id: String,
    pub vnc_view_url: String,
    pub expires_at: String,
    pub operator_control: bool,
    /// When the takeover ends unless the operator refreshes it (`null` when
    /// the operator is not in control).
    pub operator_control_expires_at: Option<String>,
}

/// What the operator gets for taking a browser over: the control link, and
/// when the takeover ends unless it is refreshed.
#[derive(Clone, PartialEq, Eq)]
pub struct Takeover {
    /// The link that lets its holder control the browser. Only ever handed
    /// to an authorized operator, never put in a listing.
    pub vnc_url: String,
    /// RFC 3339 UTC time the takeover ends.
    pub expires_at: String,
}

impl std::fmt::Debug for BrowserLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserLease")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for BrowserBox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserBox")
            .field("kind", &self.kind)
            .field("session_id", &self.session_id)
            .field("expires_at", &self.expires_at)
            .field("operator_control", &self.operator_control)
            .field(
                "operator_control_expires_at",
                &self.operator_control_expires_at,
            )
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Takeover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Takeover")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Why a takeover was not granted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakeoverRefused {
    /// The session holds no leased browser.
    NoLease,
    /// A refresh was asked for, but no takeover is running any more: it ran
    /// out or the browser was handed back. The agent may be working again, so
    /// a refresh must never quietly start a new takeover.
    Lapsed,
}

struct LeaseState {
    lease: BrowserLease,
    /// End of the operator's takeover. A takeover is a short lease of its own:
    /// once this time has passed the agent gets its browser back, so a closed
    /// laptop or crashed tab can never leave a session paused forever.
    takeover_until: Option<chrono::DateTime<chrono::Utc>>,
}

impl LeaseState {
    /// Drop a takeover that has run out, then say whether one is still on.
    fn operator_control(&mut self, now: chrono::DateTime<chrono::Utc>) -> bool {
        if self.takeover_until.is_some_and(|until| until <= now) {
            self.takeover_until = None;
        }
        self.takeover_until.is_some()
    }
}

fn rfc3339(time: chrono::DateTime<chrono::Utc>) -> String {
    time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Why a pool call failed. `status` is set when the pool itself answered.
struct PoolError {
    status: Option<u16>,
    reason: String,
}

/// Leases held by this daemon, one per Ocean session.
pub struct RemoteBrowserPool {
    http: reqwest::Client,
    cfg: RemoteBrowserConfig,
    leases: Mutex<HashMap<String, LeaseState>>,
    clock: PoolClock,
    /// Phones and desktop-tool use (see the `devices` module).
    devices: devices::DeviceState,
}

fn unavailable(reason: impl std::fmt::Display) -> String {
    format!("browser_host_unavailable: {reason}")
}

impl RemoteBrowserPool {
    pub fn new(cfg: RemoteBrowserConfig) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .unwrap_or_default();
        Self {
            http,
            cfg,
            leases: Mutex::new(HashMap::new()),
            clock: Arc::new(chrono::Utc::now),
            devices: devices::DeviceState::default(),
        }
    }

    /// Use `clock` for takeover timing (tests).
    pub fn with_clock(mut self, clock: PoolClock) -> Self {
        self.clock = clock;
        self
    }

    pub fn fallback_local(&self) -> bool {
        self.cfg.fallback_local
    }

    /// Get `session_id`'s browser from the pool. A lease this daemon already
    /// holds is renewed and reused; one the pool still holds from before a
    /// daemon restart (`409`) is adopted; otherwise a new one is created.
    pub async fn lease(&self, session_id: &str) -> Result<BrowserLease, String> {
        self.lease_checked(session_id)
            .await
            .map_err(|error| unavailable(error.reason))
    }

    /// [`Self::lease`], keeping the pool's status so a caller can tell "full"
    /// from "down".
    async fn lease_checked(&self, session_id: &str) -> Result<BrowserLease, PoolError> {
        if self.has_lease(session_id) {
            match self.renew_call(session_id).await {
                Ok(lease) => return Ok(self.store(session_id, lease)),
                Err(error) if error.status == Some(404) => {
                    self.leases().remove(session_id);
                }
                Err(error) => return Err(error),
            }
        }
        let mut body = json!({ "session_id": session_id, "headful": true });
        if let Some(seed) = &self.cfg.seed_profile {
            body["seed_profile"] = json!(seed);
        }
        let created = self
            .call(
                reqwest::Method::POST,
                &["sessions"],
                Some(body),
                LEASE_TIMEOUT,
            )
            .await;
        let lease = match created {
            Ok(value) => parse_lease(value),
            Err(error) if error.status == Some(409) => self.renew_call(session_id).await,
            Err(error) => Err(error),
        }?;
        Ok(self.store(session_id, lease))
    }

    /// Extend `session_id`'s lease. When the pool no longer knows the lease
    /// (`404`) it is forgotten here too, so [`Self::has_lease`] turns false.
    pub async fn renew(&self, session_id: &str) -> Result<BrowserLease, String> {
        match self.renew_call(session_id).await {
            Ok(lease) => {
                // Update only: a lease released while this renewal was in
                // flight must stay released, not come back as a phantom box.
                if let Some(state) = self.leases().get_mut(session_id) {
                    state.lease = lease.clone();
                }
                Ok(lease)
            }
            Err(error) => {
                if error.status == Some(404) {
                    self.leases().remove(session_id);
                }
                Err(unavailable(error.reason))
            }
        }
    }

    /// Give `session_id`'s browser back. Returns whether a lease was held.
    /// The lease is forgotten even when the pool cannot be reached: the pool
    /// expires unrenewed leases on its own.
    pub async fn release(&self, session_id: &str) -> bool {
        if self.leases().remove(session_id).is_none() {
            return false;
        }
        if let Err(error) = self
            .call(
                reqwest::Method::DELETE,
                &["sessions", session_id],
                None,
                CALL_TIMEOUT,
            )
            .await
        {
            tracing::warn!(
                reason = %error.reason,
                "browser pool release failed; the pool will expire the lease"
            );
        }
        true
    }

    /// Give every leased browser and phone back, all at once and within
    /// [`RELEASE_ALL_TIMEOUT`] in total, so an unreachable pool cannot hold up
    /// daemon shutdown. Every lease is forgotten here either way; the pool
    /// expires any it did not hear about.
    pub async fn release_all(&self) {
        let session_ids = self.session_ids();
        let phone_ids = self.phone_session_ids();
        let desktops = futures::future::join_all(
            session_ids
                .iter()
                .map(|session_id| self.release(session_id)),
        );
        let phones = futures::future::join_all(
            phone_ids
                .iter()
                .map(|session_id| self.release_phone(session_id)),
        );
        if tokio::time::timeout(RELEASE_ALL_TIMEOUT, futures::future::join(desktops, phones))
            .await
            .is_err()
        {
            tracing::warn!("browser pool release timed out; the pool will expire the leases");
            self.leases().clear();
        }
        self.forget_devices();
    }

    /// `GET /health`: the pool's own status document.
    pub async fn health(&self) -> Result<Value, String> {
        self.call(reqwest::Method::GET, &["health"], None, CALL_TIMEOUT)
            .await
            .map_err(|error| unavailable(error.reason))
    }

    pub fn has_lease(&self, session_id: &str) -> bool {
        self.leases().contains_key(session_id)
    }

    pub fn session_ids(&self) -> Vec<String> {
        self.leases().keys().cloned().collect()
    }

    /// True when `session_id`'s lease ends within `within` (or its end time
    /// cannot be read), so it should be renewed now.
    pub fn expires_within(&self, session_id: &str, within: Duration) -> bool {
        let Some(expires_at) = self
            .leases()
            .get(session_id)
            .map(|state| state.lease.expires_at.clone())
        else {
            return false;
        };
        match chrono::DateTime::parse_from_rfc3339(&expires_at) {
            Ok(expires) => {
                let left = expires.signed_duration_since(chrono::Utc::now());
                left.to_std().map_or(true, |left| left <= within)
            }
            Err(_) => true,
        }
    }

    /// Every leased browser, ordered by session id. A takeover that has run
    /// out is dropped here before the list is built.
    pub fn boxes(&self) -> Vec<BrowserBox> {
        let now = (self.clock)();
        let mut boxes: Vec<BrowserBox> = self
            .leases()
            .iter_mut()
            .map(|(session_id, state)| BrowserBox {
                kind: BoxKind::Desktop,
                session_id: session_id.clone(),
                vnc_view_url: state.lease.vnc_view_url.clone(),
                expires_at: state.lease.expires_at.clone(),
                operator_control: state.operator_control(now),
                operator_control_expires_at: state.takeover_until.map(rfc3339),
            })
            .collect();
        boxes.extend(self.phone_boxes(now));
        boxes.sort_by(|a, b| (&a.session_id, a.kind).cmp(&(&b.session_id, b.kind)));
        boxes
    }

    /// The operator takes `session_id`'s browser over, or refreshes a takeover
    /// already running: it now lasts `takeover_ttl` from this call. Returns
    /// the control link and when the takeover ends.
    ///
    /// With `refresh_only` the call only extends a takeover that is still
    /// running and is refused as [`TakeoverRefused::Lapsed`] otherwise. That is
    /// the form a client's heartbeat uses, so a heartbeat arriving late (after
    /// a sleeping laptop wakes) cannot pause an agent that already resumed.
    pub fn take_over(
        &self,
        session_id: &str,
        refresh_only: bool,
    ) -> Result<Takeover, TakeoverRefused> {
        let now = (self.clock)();
        let until = now + self.cfg.takeover_ttl;
        let mut leases = self.leases();
        let state = leases.get_mut(session_id).ok_or(TakeoverRefused::NoLease)?;
        if refresh_only && !state.operator_control(now) {
            return Err(TakeoverRefused::Lapsed);
        }
        state.takeover_until = Some(until);
        Ok(Takeover {
            vnc_url: state.lease.vnc_url.clone(),
            expires_at: rfc3339(until),
        })
    }

    /// The operator hands `session_id`'s browser back to the agent. False when
    /// the session holds no lease.
    pub fn release_takeover(&self, session_id: &str) -> bool {
        match self.leases().get_mut(session_id) {
            Some(state) => {
                state.takeover_until = None;
                true
            }
            None => false,
        }
    }

    /// Whether the operator is in control of `session_id`'s browser right now.
    /// A takeover that has run out is dropped by this check.
    pub fn operator_control(&self, session_id: &str) -> bool {
        let now = (self.clock)();
        self.leases()
            .get_mut(session_id)
            .is_some_and(|state| state.operator_control(now))
    }

    fn leases(&self) -> MutexGuard<'_, HashMap<String, LeaseState>> {
        self.leases.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Record a fresh lease document, keeping the operator-control flag.
    fn store(&self, session_id: &str, lease: BrowserLease) -> BrowserLease {
        let mut leases = self.leases();
        match leases.get_mut(session_id) {
            Some(state) => state.lease = lease.clone(),
            None => {
                leases.insert(
                    session_id.to_string(),
                    LeaseState {
                        lease: lease.clone(),
                        takeover_until: None,
                    },
                );
            }
        }
        lease
    }

    async fn renew_call(&self, session_id: &str) -> Result<BrowserLease, PoolError> {
        let value = self
            .call(
                reqwest::Method::POST,
                &["sessions", session_id, "renew"],
                None,
                CALL_TIMEOUT,
            )
            .await?;
        parse_lease(value)
    }

    async fn call(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        body: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, PoolError> {
        let local = |reason: &str| PoolError {
            status: None,
            reason: reason.to_string(),
        };
        let token = (self.cfg.token)()
            .filter(|token| !token.trim().is_empty())
            .ok_or_else(|| local("no browser pool token is configured"))?;
        // Path segments are percent-encoded here, so a session id can never
        // reach another pool route.
        let mut url = reqwest::Url::parse(&self.cfg.pool_url)
            .map_err(|_| local("the configured browser pool URL is not a valid URL"))?;
        url.path_segments_mut()
            .map_err(|_| local("the configured browser pool URL is not a valid URL"))?
            .pop_if_empty()
            .extend(segments);

        let mut request = self
            .http
            .request(method, url)
            .bearer_auth(token.trim())
            .timeout(timeout);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|error| {
            local(if error.is_timeout() {
                "the browser pool did not answer in time"
            } else if error.is_connect() {
                "could not connect to the browser pool"
            } else {
                "the request to the browser pool failed"
            })
        })?;
        let status = response.status();
        let value: Value = response.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(value);
        }
        let code = pool_code(value.get("error").and_then(Value::as_str));
        let message = pool_message(value.get("message").and_then(Value::as_str));
        Err(PoolError {
            status: Some(status.as_u16()),
            reason: format!(
                "the browser pool refused ({} {code}): {message}",
                status.as_u16()
            ),
        })
    }
}

/// The pool's error code, reduced to a short identifier.
fn pool_code(code: Option<&str>) -> String {
    let code: String = code
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .take(64)
        .collect();
    if code.is_empty() {
        "error".to_string()
    } else {
        code
    }
}

/// True for `host:port` and bare IPv4 text: the pool's isolation report names
/// the pool host's private addresses, which do not belong in a transcript.
fn is_address(word: &str) -> bool {
    let (host, port) = word.rsplit_once(':').unwrap_or((word, ""));
    let ipv4 = host.split('.').count() == 4
        && host
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()));
    let numbered_port = !port.is_empty() && port.chars().all(|c| c.is_ascii_digit());
    let named_host = !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '[' | ']' | ':'));
    ipv4 || (numbered_port && named_host)
}

/// The pool's free-text error message, made safe to show an agent: anything
/// that looks like a URL or a network address is replaced (it could be a
/// capability link or a private address), whitespace is flattened and the
/// text is cut short.
fn pool_message(message: Option<&str>) -> String {
    let words: Vec<String> = message
        .unwrap_or_default()
        .split_whitespace()
        .map(|word| {
            let bare = word.trim_end_matches([',', '.', ';', ')']);
            let tail = &word[bare.len()..];
            if word.contains("://") {
                "[url]".to_string()
            } else if is_address(bare.trim_start_matches('(')) {
                format!("[address]{tail}")
            } else {
                word.to_string()
            }
        })
        .collect();
    let text = words.join(" ");
    if text.is_empty() {
        return "no detail given".to_string();
    }
    match text.char_indices().nth(MAX_POOL_MESSAGE_CHARS) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text,
    }
}

fn parse_lease(value: Value) -> Result<BrowserLease, PoolError> {
    serde_json::from_value(value).map_err(|_| PoolError {
        status: None,
        reason: "the browser pool sent a lease this daemon cannot read".to_string(),
    })
}

/// A scripted pool for tests: a real HTTP listener on loopback that records
/// each request and answers from a closure. No browser is involved.
#[cfg(test)]
pub(crate) mod mock {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[derive(Debug, Clone)]
    pub(crate) struct Seen {
        pub method: String,
        pub path: String,
        pub authorization: Option<String>,
        pub body: Value,
    }

    pub(crate) struct MockPool {
        pub url: String,
        seen: Arc<Mutex<Vec<Seen>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for MockPool {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    pub(crate) fn lease_json(n: usize) -> Value {
        json!({
            "cdp_ws_url": format!("ws://127.0.0.1:1/devtools/browser/{n}"),
            "vnc_url": format!("http://pool.test/vnc/{n}"),
            "vnc_view_url": format!("http://pool.test/view/{n}"),
            "expires_at": (chrono::Utc::now() + chrono::Duration::seconds(600)).to_rfc3339(),
        })
    }

    pub(crate) fn error_json(code: &str, message: &str) -> Value {
        json!({ "error": code, "message": message })
    }

    impl MockPool {
        /// Serve `respond(request) -> (status, json)` until dropped.
        pub(crate) async fn start(
            respond: impl Fn(&Seen) -> (u16, Value) + Send + Sync + 'static,
        ) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let seen = Arc::new(Mutex::new(Vec::new()));
            let log = seen.clone();
            let task = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        return;
                    };
                    let Some(request) = read_request(&mut stream).await else {
                        continue;
                    };
                    let (status, body) = respond(&request);
                    log.lock().unwrap().push(request);
                    let body = body.to_string();
                    let response = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                }
            });
            Self { url, seen, task }
        }

        /// A pool that leases to anyone: `POST /sessions` and renew answer
        /// with a numbered lease, `DELETE` with `200`.
        pub(crate) async fn healthy() -> Self {
            let count = std::sync::atomic::AtomicUsize::new(0);
            Self::start(move |request| match request.method.as_str() {
                "POST" if request.path == "/sessions" => {
                    let n = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    (201, lease_json(n))
                }
                "POST" => (200, lease_json(0)),
                _ => (200, json!({ "ok": true })),
            })
            .await
        }

        pub(crate) fn seen(&self) -> Vec<Seen> {
            self.seen.lock().unwrap().clone()
        }

        /// `"METHOD /path"` for each request so far, in order.
        pub(crate) fn calls(&self) -> Vec<String> {
            self.seen()
                .iter()
                .map(|request| format!("{} {}", request.method, request.path))
                .collect()
        }

        pub(crate) fn config(&self) -> RemoteBrowserConfig {
            config(&self.url)
        }
    }

    pub(crate) fn config(pool_url: &str) -> RemoteBrowserConfig {
        RemoteBrowserConfig {
            pool_url: pool_url.to_string(),
            token: Arc::new(|| Some("test-pool-token".to_string())),
            fallback_local: false,
            seed_profile: None,
            takeover_ttl: DEFAULT_TAKEOVER_TTL,
        }
    }

    async fn read_request(stream: &mut tokio::net::TcpStream) -> Option<Seen> {
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                return None;
            }
            raw.extend_from_slice(&chunk[..read]);
            let Some(head_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
                continue;
            };
            let head = String::from_utf8_lossy(&raw[..head_end]).to_string();
            let header = |name: &str| {
                head.lines().skip(1).find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case(name)
                        .then(|| value.trim().to_string())
                })
            };
            let length: usize = header("content-length")
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            let body_start = head_end + 4;
            while raw.len() < body_start + length {
                let read = stream.read(&mut chunk).await.ok()?;
                if read == 0 {
                    return None;
                }
                raw.extend_from_slice(&chunk[..read]);
            }
            let mut first = head.lines().next()?.split_whitespace();
            return Some(Seen {
                method: first.next()?.to_string(),
                path: first.next()?.to_string(),
                authorization: header("authorization"),
                body: serde_json::from_slice(&raw[body_start..body_start + length])
                    .unwrap_or(Value::Null),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock::{error_json, lease_json, MockPool};
    use super::*;

    #[tokio::test]
    async fn lease_sends_bearer_token_and_session_then_lists_the_box() {
        let pool = MockPool::healthy().await;
        let mut cfg = pool.config();
        cfg.seed_profile = Some("seeds/work".to_string());
        let remote = RemoteBrowserPool::new(cfg);

        let lease = remote.lease("session-a").await.unwrap();
        assert_eq!(lease.cdp_ws_url, "ws://127.0.0.1:1/devtools/browser/1");

        let seen = pool.seen();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].path, "/sessions");
        assert_eq!(
            seen[0].authorization.as_deref(),
            Some("Bearer test-pool-token")
        );
        assert_eq!(
            seen[0].body,
            json!({"session_id": "session-a", "headful": true, "seed_profile": "seeds/work"})
        );

        let boxes = remote.boxes();
        assert_eq!(boxes.len(), 1);
        assert_eq!(boxes[0].session_id, "session-a");
        assert_eq!(boxes[0].vnc_view_url, "http://pool.test/view/1");
        assert_eq!(boxes[0].expires_at, lease.expires_at);
        assert!(!boxes[0].operator_control);
    }

    #[tokio::test]
    async fn renew_and_release_use_the_session_routes() {
        let pool = MockPool::healthy().await;
        let remote = RemoteBrowserPool::new(pool.config());
        remote.lease("s1").await.unwrap();
        remote.renew("s1").await.unwrap();
        // A held lease is renewed and reused, never leased twice.
        remote.lease("s1").await.unwrap();
        assert!(remote.release("s1").await);
        assert!(!remote.release("s1").await, "nothing left to release");
        assert_eq!(
            pool.calls(),
            [
                "POST /sessions",
                "POST /sessions/s1/renew",
                "POST /sessions/s1/renew",
                "DELETE /sessions/s1",
            ]
        );
        assert!(remote.boxes().is_empty());
    }

    #[tokio::test]
    async fn session_id_cannot_escape_its_path_segment() {
        let pool = MockPool::healthy().await;
        let remote = RemoteBrowserPool::new(pool.config());
        remote.lease("a/../b?x=1").await.unwrap();
        remote.release("a/../b?x=1").await;
        assert_eq!(
            pool.calls(),
            ["POST /sessions", "DELETE /sessions/a%2F..%2Fb%3Fx=1"]
        );
    }

    #[tokio::test]
    async fn pool_refusal_is_reported_with_its_code_and_message() {
        let pool = MockPool::start(|_| (503, error_json("pool_full", "no free computers"))).await;
        let remote = RemoteBrowserPool::new(pool.config());
        let error = remote.lease("s1").await.unwrap_err();
        assert_eq!(
            error,
            "browser_host_unavailable: the browser pool refused (503 pool_full): no free computers"
        );
        assert!(remote.boxes().is_empty(), "a refused lease is not recorded");
    }

    #[tokio::test]
    async fn pool_down_is_reported_without_leaking_the_address() {
        // Bind then drop: the port is closed, so the connection is refused.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let remote = RemoteBrowserPool::new(mock::config(&url));

        let error = remote.lease("s1").await.unwrap_err();
        assert_eq!(
            error,
            "browser_host_unavailable: could not connect to the browser pool"
        );
        assert!(remote
            .health()
            .await
            .unwrap_err()
            .starts_with("browser_host_unavailable:"));
    }

    #[tokio::test]
    async fn missing_token_never_calls_the_pool() {
        let pool = MockPool::healthy().await;
        let mut cfg = pool.config();
        cfg.token = Arc::new(|| None);
        let remote = RemoteBrowserPool::new(cfg);
        let error = remote.lease("s1").await.unwrap_err();
        assert_eq!(
            error,
            "browser_host_unavailable: no browser pool token is configured"
        );
        assert!(pool.calls().is_empty());
    }

    #[tokio::test]
    async fn lease_the_pool_already_holds_is_adopted_after_a_conflict() {
        let pool = MockPool::start(|request| match request.path.as_str() {
            "/sessions" => (409, error_json("session_exists", "already leased")),
            _ => (200, lease_json(7)),
        })
        .await;
        let remote = RemoteBrowserPool::new(pool.config());
        let lease = remote.lease("s1").await.unwrap();
        assert_eq!(lease.vnc_url, "http://pool.test/vnc/7");
        assert_eq!(pool.calls(), ["POST /sessions", "POST /sessions/s1/renew"]);
        assert!(remote.has_lease("s1"));
    }

    #[tokio::test]
    async fn lease_the_pool_forgot_is_dropped_on_renew_and_leased_again() {
        let pool = MockPool::start(|request| {
            if request.path.ends_with("/renew") {
                (404, error_json("unknown_session", "no such lease"))
            } else {
                (201, lease_json(1))
            }
        })
        .await;
        let remote = RemoteBrowserPool::new(pool.config());
        remote.lease("s1").await.unwrap();
        remote.take_over("s1", false).unwrap();

        assert!(remote
            .renew("s1")
            .await
            .unwrap_err()
            .contains("404 unknown_session"));
        assert!(!remote.has_lease("s1"), "a lost lease is forgotten");
        assert!(!remote.operator_control("s1"));

        remote.lease("s1").await.unwrap();
        remote.lease("s1").await.expect("lost again, leased again");
        assert_eq!(
            pool.calls(),
            [
                "POST /sessions",
                "POST /sessions/s1/renew",
                "POST /sessions",
                "POST /sessions/s1/renew",
                "POST /sessions",
            ]
        );
    }

    /// A clock the test moves by hand.
    fn test_clock() -> (PoolClock, Arc<Mutex<chrono::DateTime<chrono::Utc>>>) {
        let now = Arc::new(Mutex::new(
            chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
                .unwrap()
                .to_utc(),
        ));
        let read = now.clone();
        (Arc::new(move || *read.lock().unwrap()), now)
    }

    #[tokio::test]
    async fn takeover_survives_renewal_and_needs_a_lease() {
        let pool = MockPool::healthy().await;
        let remote = RemoteBrowserPool::new(pool.config());
        assert_eq!(
            remote.take_over("s1", false).unwrap_err(),
            TakeoverRefused::NoLease
        );
        assert!(!remote.release_takeover("s1"));
        remote.lease("s1").await.unwrap();
        assert!(remote.take_over("s1", false).is_ok());
        remote.renew("s1").await.unwrap();
        assert!(remote.operator_control("s1"));
        assert!(remote.boxes()[0].operator_control);
        assert!(remote.release_takeover("s1"));
        assert!(!remote.operator_control("s1"));
        assert_eq!(remote.boxes()[0].operator_control_expires_at, None);
    }

    #[tokio::test]
    async fn takeover_refresh_extends_it_and_a_lapsed_one_is_released() {
        let pool = MockPool::healthy().await;
        let (clock, now) = test_clock();
        let remote = RemoteBrowserPool::new(pool.config()).with_clock(clock);
        let advance = |secs| *now.lock().unwrap() += chrono::Duration::seconds(secs);
        remote.lease("s1").await.unwrap();

        assert_eq!(
            remote.take_over("s1", true).unwrap_err(),
            TakeoverRefused::Lapsed,
            "a refresh never starts a takeover"
        );
        let first = remote.take_over("s1", false).unwrap();
        assert_eq!(first.expires_at, "2026-01-01T00:02:00Z");
        assert_eq!(first.vnc_url, "http://pool.test/vnc/1");
        advance(100);
        // Refreshing is the same call: the takeover now ends 120s from here.
        assert_eq!(
            remote.take_over("s1", true).unwrap().expires_at,
            "2026-01-01T00:03:40Z"
        );
        advance(119);
        assert!(remote.operator_control("s1"), "219s in: still refreshed");
        let listed = &remote.boxes()[0];
        assert!(listed.operator_control);
        assert_eq!(
            listed.operator_control_expires_at.as_deref(),
            Some("2026-01-01T00:03:40Z")
        );

        advance(1);
        // Nobody refreshed: the listing itself hands the browser back.
        let listed = &remote.boxes()[0];
        assert!(!listed.operator_control);
        assert_eq!(listed.operator_control_expires_at, None);
        assert!(!remote.operator_control("s1"));
        assert!(remote.has_lease("s1"), "only the takeover ended");

        // A heartbeat that arrives late must not pause the agent again...
        assert_eq!(
            remote.take_over("s1", true).unwrap_err(),
            TakeoverRefused::Lapsed
        );
        assert!(!remote.operator_control("s1"));
        // ...and neither may one sent after the browser was handed back.
        remote.take_over("s1", false).unwrap();
        remote.release_takeover("s1");
        assert_eq!(
            remote.take_over("s1", true).unwrap_err(),
            TakeoverRefused::Lapsed
        );
        // Only a plain takeover starts one.
        assert!(remote.take_over("s1", false).is_ok());
    }

    #[tokio::test]
    async fn renewal_never_brings_a_released_lease_back() {
        let pool = MockPool::healthy().await;
        let remote = RemoteBrowserPool::new(pool.config());
        // The pool still answers 200 to a renew for a session this daemon no
        // longer holds (its DELETE has not been processed yet).
        remote.renew("released").await.unwrap();
        assert!(!remote.has_lease("released"));
        assert!(remote.boxes().is_empty(), "no phantom box");
    }

    #[tokio::test]
    async fn release_all_gives_every_lease_back() {
        let pool = MockPool::healthy().await;
        let remote = RemoteBrowserPool::new(pool.config());
        for session in ["a", "b", "c"] {
            remote.lease(session).await.unwrap();
        }
        remote.release_all().await;
        assert!(remote.boxes().is_empty());
        let mut deletes: Vec<String> = pool.calls().into_iter().skip(3).collect();
        deletes.sort();
        assert_eq!(
            deletes,
            [
                "DELETE /sessions/a",
                "DELETE /sessions/b",
                "DELETE /sessions/c"
            ]
        );
    }

    #[tokio::test]
    async fn session_ids_is_empty_for_a_fresh_pool() {
        let pool = MockPool::healthy().await;
        let remote = RemoteBrowserPool::new(pool.config());
        assert!(remote.session_ids().is_empty());
    }

    #[tokio::test]
    async fn session_ids_lists_leased_sessions_until_released() {
        let pool = MockPool::healthy().await;
        let remote = RemoteBrowserPool::new(pool.config());
        remote.lease("s1").await.unwrap();
        remote.lease("s2").await.unwrap();
        let mut ids = remote.session_ids();
        ids.sort();
        assert_eq!(ids, ["s1", "s2"]);

        assert!(remote.release("s1").await);
        assert_eq!(remote.session_ids(), ["s2"]);
    }

    #[tokio::test]
    async fn session_ids_lists_a_twice_leased_session_once() {
        let pool = MockPool::healthy().await;
        let remote = RemoteBrowserPool::new(pool.config());
        remote.lease("s1").await.unwrap();
        remote.lease("s1").await.unwrap();
        assert_eq!(remote.session_ids(), ["s1"]);
    }

    #[tokio::test(start_paused = true)]
    async fn release_all_is_bounded_when_the_pool_never_answers() {
        // A listener that accepts and then says nothing.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let remote = RemoteBrowserPool::new(mock::config(&url));
        for session in ["a", "b"] {
            remote.leases().insert(
                session.to_string(),
                LeaseState {
                    lease: serde_json::from_value(lease_json(1)).unwrap(),
                    takeover_until: None,
                },
            );
        }
        let started = tokio::time::Instant::now();
        remote.release_all().await;
        assert!(started.elapsed() <= RELEASE_ALL_TIMEOUT + Duration::from_secs(1));
        assert!(remote.boxes().is_empty(), "leases are forgotten either way");
        drop(listener);
    }

    #[test]
    fn pool_error_text_is_short_and_carries_no_links() {
        assert_eq!(pool_code(Some("pool_full")), "pool_full");
        assert_eq!(pool_code(Some("bad code\n<x>")), "badcodex");
        assert_eq!(pool_code(None), "error");
        assert_eq!(
            pool_message(Some(
                "see  http://pool.internal:7790/b/s1/cap/vnc\nfor  details"
            )),
            "see [url] for details"
        );
        assert_eq!(pool_message(Some("  ")), "no detail given");
        let long = pool_message(Some(&"é".repeat(500)));
        assert_eq!(long.chars().count(), MAX_POOL_MESSAGE_CHARS + 1);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn is_address_matches_host_port_pairs_and_bare_ipv4_only() {
        assert!(is_address("10.0.0.5"));
        assert!(is_address("10.0.0.5:7790"));
        assert!(is_address("pool.internal:7790"));
        assert!(is_address("[::1]:8080"));
        assert!(!is_address("pool.internal"));
        assert!(!is_address("1.2.3"));
        assert!(!is_address("host:abc"));
        assert!(!is_address("word"));
        assert!(!is_address(""));
    }

    #[test]
    fn debug_output_never_shows_capability_links() {
        let lease: BrowserLease = serde_json::from_value(lease_json(9)).unwrap();
        let takeover = Takeover {
            vnc_url: lease.vnc_url.clone(),
            expires_at: "2026-01-01T00:02:00Z".to_string(),
        };
        let listed = BrowserBox {
            kind: BoxKind::Desktop,
            session_id: "s1".to_string(),
            vnc_view_url: lease.vnc_view_url.clone(),
            expires_at: lease.expires_at.clone(),
            operator_control: false,
            operator_control_expires_at: None,
        };
        let printed = format!("{lease:?} {takeover:?} {listed:?}");
        assert!(!printed.contains("://"), "{printed}");
        assert!(
            !serde_json::to_string(&listed).unwrap().contains("/vnc/"),
            "a serialized box carries the watch link only"
        );
    }

    #[tokio::test]
    async fn expiry_check_reads_the_lease_end_time() {
        let pool = MockPool::start(|request| {
            let mut lease = lease_json(1);
            if request.path.ends_with("/renew") {
                lease["expires_at"] = json!("not a time");
            }
            (200, lease)
        })
        .await;
        let remote = RemoteBrowserPool::new(pool.config());
        remote.lease("s1").await.unwrap();
        assert!(!remote.expires_within("s1", Duration::from_secs(60)));
        assert!(remote.expires_within("s1", Duration::from_secs(601)));
        assert!(!remote.expires_within("unknown", Duration::from_secs(601)));
        remote.renew("s1").await.unwrap();
        assert!(
            remote.expires_within("s1", Duration::from_secs(1)),
            "an unreadable end time is renewed now"
        );
    }
}
