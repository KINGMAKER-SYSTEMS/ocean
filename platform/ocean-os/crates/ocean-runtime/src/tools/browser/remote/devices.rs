//! Whole-computer and phone control through the pool, beyond the browser.
//!
//! A leased desktop box is a full computer and a session can also lease a
//! phone. The pool runs a closed list of actions on each (it owns the
//! allow-list; nothing here re-validates more strictly):
//!
//! - `POST /sessions/{id}/desktop {"action", ...}` on the session's desktop
//!   box (the same lease the browser tools use)
//! - `POST /sessions {"session_id","kind":"phone"}` leases a phone;
//!   `POST /sessions/{id}/renew?kind=phone`, `DELETE /sessions/{id}?kind=phone`
//! - `POST /sessions/{id}/phone {"action", ...}` on the session's phone
//!
//! An action answers `200 {"result": ...}`, or `200 image/png` for a
//! screenshot. This is plain HTTP and compiles in every build: no CDP is
//! involved, so no Chromium code is needed to drive a desktop or a phone.
//!
//! Errors a tool can see start with one stable word, `<kind>` being `desktop`
//! or `phone`:
//! - `<kind>_operator_control:` the operator has taken this box over
//! - `<kind>_host_unavailable:` the pool is down, refuses, could not lease,
//!   or is an older pool without these routes
//! - `<kind>_busy:` the pool is at capacity (`429`)
//! - `<kind>_invalid_request:` the pool answered `400`, `404`, `409` or `413`
//! - `<kind>_action_failed:` the pool answered `422`, `502` or `504`

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    pool_code, pool_message, rfc3339, BrowserBox, RemoteBrowserPool, Takeover, TakeoverRefused,
    CALL_TIMEOUT,
};

/// A phone boots Android before its lease is handed out.
const PHONE_LEASE_TIMEOUT: Duration = Duration::from_secs(200);
/// Longest ordinary action (typing a long text) plus the pool's own margins.
const ACTION_TIMEOUT: Duration = Duration::from_secs(100);
/// Installing an APK streams the file to the phone.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(330);
/// A device lease that ends within this window is renewed by upkeep.
const RENEW_WITHIN: Duration = Duration::from_secs(90);
/// What the pool answers (with `404 not_found`) on a route it does not have.
const NO_ROUTE_MESSAGE: &str = "no such endpoint";
/// Largest action answer read into memory (a screenshot is a few MB at most).
const MAX_REPLY_BYTES: usize = 32 * 1024 * 1024;

/// Which of a session's boxes is meant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BoxKind {
    Desktop,
    Phone,
}

impl BoxKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Phone => "phone",
        }
    }
}

/// What an action returned.
#[derive(Debug, Clone, PartialEq)]
pub enum DeviceReply {
    /// The `result` value of a JSON answer (`null` for "done").
    Json(Value),
    /// A PNG screenshot.
    Png(Vec<u8>),
}

struct PhoneState {
    vnc_url: String,
    vnc_view_url: String,
    expires_at: String,
    takeover_until: Option<chrono::DateTime<chrono::Utc>>,
    last_used: Instant,
}

impl PhoneState {
    fn operator_control(&mut self, now: chrono::DateTime<chrono::Utc>) -> bool {
        if self.takeover_until.is_some_and(|until| until <= now) {
            self.takeover_until = None;
        }
        self.takeover_until.is_some()
    }
}

/// Held while one action of a box is at the pool.
type BoxQueue = Arc<tokio::sync::Mutex<()>>;

/// Device-side state kept beside the browser leases.
#[derive(Default)]
pub(super) struct DeviceState {
    phones: Mutex<HashMap<String, PhoneState>>,
    /// Sessions whose desktop box a `desktop_*` tool used, and when. While a
    /// session is listed here its lease is kept even with no browser attached.
    desktop_used: Mutex<HashMap<String, Instant>>,
    /// Sessions holding a device box whose last turn has ended, and when.
    /// Ocean has no "session ended" event, so this is the release signal.
    turn_ended: Mutex<HashMap<String, Instant>>,
    /// One queue per box: this daemon sends a box one action at a time, so
    /// an action never waits inside the pool, where a takeover cannot stop it.
    queues: Mutex<HashMap<(BoxKind, String), BoxQueue>>,
}

#[derive(Deserialize)]
struct PhoneLease {
    /// Must be `"phone"`: an older pool ignores the requested kind and hands
    /// out the session's desktop box instead.
    #[serde(default)]
    kind: String,
    vnc_url: String,
    vnc_view_url: String,
    expires_at: String,
}

/// A pool call that did not succeed. `status` is `None` when the pool never
/// answered.
struct Failure {
    status: Option<u16>,
    code: String,
    message: String,
}

impl Failure {
    fn local(message: &str) -> Self {
        Self {
            status: None,
            code: String::new(),
            message: message.to_string(),
        }
    }

    /// The pool says it holds no lease for the session. An unknown route is
    /// also a `404 not_found` (an older pool has no action routes); that one
    /// must not be read as "lease gone".
    fn lease_gone(&self) -> bool {
        self.status == Some(404) && self.code == "not_found" && !self.no_route()
    }

    fn no_route(&self) -> bool {
        self.status == Some(404) && self.message == NO_ROUTE_MESSAGE
    }

    /// [`Self::text`] for an action call.
    fn action_text(&self, kind: BoxKind) -> String {
        if self.no_route() {
            return format!(
                "{0}_host_unavailable: the pool has no {0} actions; update the pool",
                kind.as_str()
            );
        }
        self.text(kind)
    }

    /// The tool-facing error for `kind`, with its stable first word.
    fn text(&self, kind: BoxKind) -> String {
        let kind = kind.as_str();
        let Some(status) = self.status else {
            return format!("{kind}_host_unavailable: {}", self.message);
        };
        let detail = format!("{}: {}", self.code, self.message);
        match status {
            429 => format!("{kind}_busy: {detail}"),
            400 | 404 | 409 | 413 => format!("{kind}_invalid_request: {detail}"),
            422 | 502 | 504 => format!("{kind}_action_failed: {detail}"),
            _ => format!(
                "{kind}_host_unavailable: the pool refused ({status} {}): {}",
                self.code, self.message
            ),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn operator_control_text(kind: BoxKind) -> String {
    format!(
        "{0}_operator_control: the operator has taken over this session's {0}. Nothing was done. \
         Do not retry in a loop: wait, or ask the operator to hand it back.",
        kind.as_str()
    )
}

impl RemoteBrowserPool {
    /// Run one allow-listed action on `session_id`'s desktop box or phone,
    /// leasing the box first when the session holds none. `args` are the
    /// action's parameters, passed to the pool as they are. An action that
    /// `mutates` is refused while the operator has taken that box over.
    pub async fn device_action(
        &self,
        kind: BoxKind,
        session_id: &str,
        action: &str,
        args: &Value,
        mutates: bool,
    ) -> Result<DeviceReply, String> {
        let refused = || mutates && self.box_operator_control(kind, session_id);
        if refused() {
            return Err(operator_control_text(kind));
        }
        // The pool runs one action at a time per box and knows nothing about
        // takeovers: an action queued there would still run after the
        // operator took the box. So the wait happens here, and the takeover
        // is checked again once it is this action's turn.
        let queue = self.box_queue(kind, session_id);
        let _turn = queue.lock().await;
        self.ensure_device_lease(kind, session_id).await?;
        // Waiting and leasing can take minutes (a phone boots). If the
        // operator took the box over meanwhile, this call must not act on it.
        if refused() {
            return Err(operator_control_text(kind));
        }
        self.touch_device(kind, session_id);
        match self.action_call(kind, session_id, action, args).await {
            // The pool no longer has the lease (expired or reaped): lease a
            // fresh box and try once more.
            Err(failure) if failure.lease_gone() => {
                self.replace_device_lease(kind, session_id).await?;
                if refused() {
                    return Err(operator_control_text(kind));
                }
                self.touch_device(kind, session_id);
                self.action_call(kind, session_id, action, args).await
            }
            other => other,
        }
        .map_err(|failure| failure.action_text(kind))
    }

    /// Whether the operator is in control of that box right now. A takeover
    /// that has run out is dropped by this check.
    pub fn box_operator_control(&self, kind: BoxKind, session_id: &str) -> bool {
        match kind {
            BoxKind::Desktop => self.operator_control(session_id),
            BoxKind::Phone => {
                let now = (self.clock)();
                lock(&self.devices.phones)
                    .get_mut(session_id)
                    .is_some_and(|phone| phone.operator_control(now))
            }
        }
    }

    /// The operator takes that box over, or refreshes a takeover already
    /// running. With `refresh_only` it only extends a takeover that is still
    /// running ([`TakeoverRefused::Lapsed`] otherwise), exactly as
    /// [`Self::take_over`] does for the desktop box: a late heartbeat must
    /// never pause an agent that already got its phone back.
    pub fn take_over_box(
        &self,
        kind: BoxKind,
        session_id: &str,
        refresh_only: bool,
    ) -> Result<Takeover, TakeoverRefused> {
        if kind == BoxKind::Desktop {
            return self.take_over(session_id, refresh_only);
        }
        let now = (self.clock)();
        let until = now + self.cfg.takeover_ttl;
        let mut phones = lock(&self.devices.phones);
        let phone = phones.get_mut(session_id).ok_or(TakeoverRefused::NoLease)?;
        if refresh_only && !phone.operator_control(now) {
            return Err(TakeoverRefused::Lapsed);
        }
        phone.takeover_until = Some(until);
        // Being watched and driven by the operator counts as use.
        phone.last_used = Instant::now();
        Ok(Takeover {
            vnc_url: phone.vnc_url.clone(),
            expires_at: rfc3339(until),
        })
    }

    /// The operator hands that box back. False when the session holds none.
    pub fn release_takeover_box(&self, kind: BoxKind, session_id: &str) -> bool {
        if kind == BoxKind::Desktop {
            return self.release_takeover(session_id);
        }
        match lock(&self.devices.phones).get_mut(session_id) {
            Some(phone) => {
                phone.takeover_until = None;
                true
            }
            None => false,
        }
    }

    pub fn has_phone(&self, session_id: &str) -> bool {
        lock(&self.devices.phones).contains_key(session_id)
    }

    /// True while a `desktop_*` tool has used `session_id`'s box recently
    /// enough that its lease (and any browser on it) must be kept.
    pub fn desktop_in_use(&self, session_id: &str) -> bool {
        lock(&self.devices.desktop_used).contains_key(session_id)
    }

    /// Give `session_id`'s phone back. Returns whether one was held. The
    /// lease is forgotten even when the pool cannot be reached: the pool
    /// expires unrenewed leases on its own.
    pub async fn release_phone(&self, session_id: &str) -> bool {
        if lock(&self.devices.phones).remove(session_id).is_none() {
            return false;
        }
        if let Err(failure) = self
            .device_call(
                reqwest::Method::DELETE,
                &["sessions", session_id],
                true,
                None,
                CALL_TIMEOUT,
            )
            .await
        {
            tracing::warn!(
                reason = %failure.message,
                "phone release failed; the pool will expire the lease"
            );
        }
        true
    }

    pub(super) fn phone_session_ids(&self) -> Vec<String> {
        lock(&self.devices.phones).keys().cloned().collect()
    }

    /// Forget every device box (shutdown: the pool expires what it still holds).
    pub(super) fn forget_devices(&self) {
        lock(&self.devices.phones).clear();
        lock(&self.devices.desktop_used).clear();
        lock(&self.devices.turn_ended).clear();
        lock(&self.devices.queues).clear();
    }

    /// A turn of `session_id` started: its device boxes are in use again.
    pub fn device_turn_started(&self, session_id: &str) {
        lock(&self.devices.turn_ended).remove(session_id);
    }

    /// A turn of `session_id` ended. Unless another starts, upkeep gives the
    /// session's phone and desktop-tool box back `after_turn` from now.
    pub fn device_turn_finished(&self, session_id: &str) {
        if self.has_phone(session_id) || self.desktop_in_use(session_id) {
            lock(&self.devices.turn_ended).insert(session_id.to_string(), Instant::now());
        }
    }

    /// One entry per leased phone, for the operator's grid.
    pub(super) fn phone_boxes(&self, now: chrono::DateTime<chrono::Utc>) -> Vec<BrowserBox> {
        lock(&self.devices.phones)
            .iter_mut()
            .map(|(session_id, phone)| BrowserBox {
                kind: BoxKind::Phone,
                session_id: session_id.clone(),
                vnc_view_url: phone.vnc_view_url.clone(),
                expires_at: phone.expires_at.clone(),
                operator_control: phone.operator_control(now),
                operator_control_expires_at: phone.takeover_until.map(rfc3339),
            })
            .collect()
    }

    /// One pass of device upkeep. Gives back a phone, or a desktop box only
    /// `desktop_*` tools were using, once it has been unused for `idle` or
    /// its session's last turn ended `after_turn` ago (never while the
    /// operator has it), and renews device leases that are about to end.
    /// `has_browser` says whether a browser is attached to a session's
    /// desktop box; such a box is the browser backend's to release.
    pub async fn maintain_devices(
        &self,
        idle: Duration,
        after_turn: Duration,
        has_browser: impl Fn(&str) -> bool,
    ) {
        let now = Instant::now();
        let turn_ended = lock(&self.devices.turn_ended).clone();
        let done = |session_id: &str, last_used: Instant| {
            now.saturating_duration_since(last_used) >= idle
                || turn_ended
                    .get(session_id)
                    .is_some_and(|ended| now.saturating_duration_since(*ended) >= after_turn)
        };
        let phones: Vec<(String, Instant, String)> = lock(&self.devices.phones)
            .iter()
            .map(|(id, phone)| (id.clone(), phone.last_used, phone.expires_at.clone()))
            .collect();
        for (session_id, last_used, expires_at) in phones {
            if self.box_operator_control(BoxKind::Phone, &session_id) {
                if let Some(phone) = lock(&self.devices.phones).get_mut(&session_id) {
                    phone.last_used = now;
                }
            } else if done(&session_id, last_used) {
                self.release_phone(&session_id).await;
                continue;
            }
            if ends_within(&expires_at, RENEW_WITHIN) {
                if let Err(failure) = self.renew_phone(&session_id).await {
                    tracing::warn!(reason = %failure.message, "phone lease renewal failed");
                }
            }
        }

        let desktops: Vec<(String, Instant)> = lock(&self.devices.desktop_used)
            .iter()
            .map(|(id, used)| (id.clone(), *used))
            .collect();
        for (session_id, last_used) in desktops {
            if !self.has_lease(&session_id) {
                lock(&self.devices.desktop_used).remove(&session_id);
                continue;
            }
            if self.operator_control(&session_id) {
                lock(&self.devices.desktop_used).insert(session_id.clone(), now);
            } else if done(&session_id, last_used) {
                lock(&self.devices.desktop_used).remove(&session_id);
                if !has_browser(&session_id) {
                    self.release(&session_id).await;
                }
                continue;
            }
            if self.expires_within(&session_id, RENEW_WITHIN) {
                if let Err(reason) = self.renew(&session_id).await {
                    tracing::warn!(%reason, "desktop lease renewal failed");
                }
            }
        }
        // A turn-end mark is only kept while the session still holds a box.
        let mut turn_ended = lock(&self.devices.turn_ended);
        turn_ended
            .retain(|session_id, _| self.has_phone(session_id) || self.desktop_in_use(session_id));
        drop(turn_ended);
        // A queue nobody is waiting in, for a box that is gone, is dropped.
        lock(&self.devices.queues).retain(|(kind, session_id), queue| {
            Arc::strong_count(queue) > 1
                || match kind {
                    BoxKind::Desktop => self.has_lease(session_id),
                    BoxKind::Phone => self.has_phone(session_id),
                }
        });
    }

    async fn ensure_device_lease(&self, kind: BoxKind, session_id: &str) -> Result<(), String> {
        match kind {
            BoxKind::Desktop => {
                if self.has_lease(session_id) {
                    return Ok(());
                }
                self.lease_checked(session_id)
                    .await
                    .map(|_| ())
                    .map_err(|error| match error.status {
                        Some(429) => format!("desktop_busy: {}", error.reason),
                        _ => format!("desktop_host_unavailable: {}", error.reason),
                    })
            }
            BoxKind::Phone => {
                if self.has_phone(session_id) {
                    return Ok(());
                }
                self.lease_phone(session_id).await.map_err(|failure| {
                    match failure.status {
                        // No box exists yet, so every refusal but "full" means
                        // the phone host cannot serve this session right now.
                        Some(429) | None => failure.text(kind),
                        Some(status) => format!(
                            "phone_host_unavailable: the pool refused ({status} {}): {}",
                            failure.code, failure.message
                        ),
                    }
                })
            }
        }
    }

    fn box_queue(&self, kind: BoxKind, session_id: &str) -> BoxQueue {
        lock(&self.devices.queues)
            .entry((kind, session_id.to_string()))
            .or_default()
            .clone()
    }

    fn touch_device(&self, kind: BoxKind, session_id: &str) {
        let now = Instant::now();
        match kind {
            BoxKind::Desktop => {
                lock(&self.devices.desktop_used).insert(session_id.to_string(), now);
            }
            BoxKind::Phone => {
                if let Some(phone) = lock(&self.devices.phones).get_mut(session_id) {
                    phone.last_used = now;
                }
            }
        }
    }

    /// The pool dropped this box's lease: get a fresh one. A takeover the
    /// operator is running on the session's box stays on, so the agent's
    /// tools do not resume behind the operator's back.
    async fn replace_device_lease(&self, kind: BoxKind, session_id: &str) -> Result<(), String> {
        match kind {
            BoxKind::Desktop => {
                let takeover_until = self
                    .leases()
                    .remove(session_id)
                    .and_then(|state| state.takeover_until);
                self.ensure_device_lease(kind, session_id).await?;
                if let Some(state) = self.leases().get_mut(session_id) {
                    state.takeover_until = takeover_until;
                }
            }
            BoxKind::Phone => {
                let takeover_until = lock(&self.devices.phones)
                    .remove(session_id)
                    .and_then(|phone| phone.takeover_until);
                self.ensure_device_lease(kind, session_id).await?;
                if let Some(phone) = lock(&self.devices.phones).get_mut(session_id) {
                    phone.takeover_until = takeover_until;
                }
            }
        }
        Ok(())
    }

    /// Lease a phone; one the pool still holds from before a daemon restart
    /// (`409`) is adopted through renew.
    async fn lease_phone(&self, session_id: &str) -> Result<(), Failure> {
        let body = json!({ "session_id": session_id, "kind": "phone" });
        let created = self
            .device_call(
                reqwest::Method::POST,
                &["sessions"],
                false,
                Some(body),
                PHONE_LEASE_TIMEOUT,
            )
            .await;
        let lease = match created {
            Ok(value) => parse_phone(value)?,
            Err(failure) if failure.status == Some(409) && failure.code == "session_exists" => {
                return self.renew_phone(session_id).await;
            }
            Err(failure) => return Err(failure),
        };
        self.store_phone(session_id, lease);
        Ok(())
    }

    async fn renew_phone(&self, session_id: &str) -> Result<(), Failure> {
        let renewed = self
            .device_call(
                reqwest::Method::POST,
                &["sessions", session_id, "renew"],
                true,
                None,
                CALL_TIMEOUT,
            )
            .await;
        match renewed {
            Ok(value) => {
                self.store_phone(session_id, parse_phone(value)?);
                Ok(())
            }
            Err(failure) => {
                if failure.status == Some(404) {
                    lock(&self.devices.phones).remove(session_id);
                }
                Err(failure)
            }
        }
    }

    /// Record a fresh phone document, keeping a running takeover.
    fn store_phone(&self, session_id: &str, lease: PhoneLease) {
        let mut phones = lock(&self.devices.phones);
        match phones.get_mut(session_id) {
            Some(phone) => {
                phone.vnc_url = lease.vnc_url;
                phone.vnc_view_url = lease.vnc_view_url;
                phone.expires_at = lease.expires_at;
            }
            None => {
                phones.insert(
                    session_id.to_string(),
                    PhoneState {
                        vnc_url: lease.vnc_url,
                        vnc_view_url: lease.vnc_view_url,
                        expires_at: lease.expires_at,
                        takeover_until: None,
                        last_used: Instant::now(),
                    },
                );
            }
        }
    }

    async fn action_call(
        &self,
        kind: BoxKind,
        session_id: &str,
        action: &str,
        args: &Value,
    ) -> Result<DeviceReply, Failure> {
        // The pool treats a missing parameter as "use the default" and
        // refuses a null one, so nulls a model sent are left out.
        let mut body = serde_json::Map::new();
        if let Some(args) = args.as_object() {
            for (name, value) in args {
                if !value.is_null() {
                    body.insert(name.clone(), value.clone());
                }
            }
        }
        body.insert("action".to_string(), json!(action));
        let timeout = if action == "install_apk" {
            INSTALL_TIMEOUT
        } else {
            ACTION_TIMEOUT
        };
        let response = self
            .device_send(
                reqwest::Method::POST,
                &["sessions", session_id, kind.as_str()],
                false,
                Some(Value::Object(body)),
                timeout,
            )
            .await?;
        let png = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("image/png"));
        let bytes = read_capped(response).await?;
        if png {
            return Ok(DeviceReply::Png(bytes));
        }
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|_| Failure::local("the pool sent an answer this daemon cannot read"))?;
        Ok(DeviceReply::Json(
            value.get("result").cloned().unwrap_or(Value::Null),
        ))
    }

    /// A pool call that answers JSON.
    async fn device_call(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        phone_query: bool,
        body: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, Failure> {
        let response = self
            .device_send(method, segments, phone_query, body, timeout)
            .await?;
        let bytes = read_capped(response).await?;
        Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// Send one pool request and return its successful response; a refusal
    /// becomes a [`Failure`] carrying the pool's status, code and message.
    /// `phone_query` adds `?kind=phone`.
    async fn device_send(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        phone_query: bool,
        body: Option<Value>,
        timeout: Duration,
    ) -> Result<reqwest::Response, Failure> {
        let token = (self.cfg.token)()
            .filter(|token| !token.trim().is_empty())
            .ok_or_else(|| Failure::local("no browser pool token is configured"))?;
        let bad_url = || Failure::local("the configured browser pool URL is not a valid URL");
        // Path segments are percent-encoded here, so a session id can never
        // reach another pool route.
        let mut url = reqwest::Url::parse(&self.cfg.pool_url).map_err(|_| bad_url())?;
        url.path_segments_mut()
            .map_err(|_| bad_url())?
            .pop_if_empty()
            .extend(segments);
        if phone_query {
            url.query_pairs_mut().append_pair("kind", "phone");
        }
        let mut request = self
            .http
            .request(method, url)
            .bearer_auth(token.trim())
            .timeout(timeout);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|error| {
            Failure::local(if error.is_timeout() {
                "the pool did not answer in time"
            } else if error.is_connect() {
                "could not connect to the pool"
            } else {
                "the request to the pool failed"
            })
        })?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let value: Value = response.json().await.unwrap_or(Value::Null);
        // The pool's text is shown to the agent: shortened, with links and
        // addresses removed, like the browser client's errors.
        Err(Failure {
            status: Some(status.as_u16()),
            code: pool_code(value.get("error").and_then(Value::as_str)),
            message: pool_message(value.get("message").and_then(Value::as_str)),
        })
    }
}

async fn read_capped(mut response: reqwest::Response) -> Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if bytes.len() + chunk.len() > MAX_REPLY_BYTES {
                    return Err(Failure::local("the pool's answer was too large"));
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(bytes),
            Err(_) => return Err(Failure::local("the pool's answer was cut off")),
        }
    }
}

fn parse_phone(value: Value) -> Result<PhoneLease, Failure> {
    let lease: PhoneLease = serde_json::from_value(value)
        .map_err(|_| Failure::local("the pool sent a phone lease this daemon cannot read"))?;
    if lease.kind != "phone" {
        // An older pool ignores `kind` and answers with the session's desktop
        // box. Treating that as a phone would hand the operator the wrong
        // box and later release the agent's computer.
        return Err(Failure::local(
            "the pool does not lease phones (it answered with a desktop box); update the pool",
        ));
    }
    Ok(lease)
}

/// True when the RFC 3339 time is within `within` from now, or unreadable.
fn ends_within(expires_at: &str, within: Duration) -> bool {
    match chrono::DateTime::parse_from_rfc3339(expires_at) {
        Ok(expires) => expires
            .signed_duration_since(chrono::Utc::now())
            .to_std()
            .map_or(true, |left| left <= within),
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::super::mock::{error_json, lease_json, MockPool, Seen};
    use super::*;
    use std::sync::Arc;

    fn phone_json(n: usize) -> Value {
        json!({
            "kind": "phone",
            "session_id": "s1",
            "vnc_url": format!("http://pool.test/phone/{n}"),
            "vnc_view_url": format!("http://pool.test/phone-view/{n}"),
            "expires_at": (chrono::Utc::now() + chrono::Duration::seconds(600)).to_rfc3339(),
            "screen": {"width": 720, "height": 1280, "dpi": 320},
        })
    }

    /// A pool that leases desktops and phones and answers every action "done".
    fn respond(request: &Seen) -> (u16, Value) {
        let phone = request.body["kind"] == "phone" || request.path.contains("kind=phone");
        match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/sessions") if phone => (201, phone_json(1)),
            ("POST", "/sessions") => (201, lease_json(1)),
            ("POST", path) if path.contains("/renew") && phone => (200, phone_json(2)),
            ("POST", path) if path.ends_with("/renew") => (200, lease_json(2)),
            ("POST", _) => (200, json!({ "result": null })),
            _ => (200, json!({ "status": "released" })),
        }
    }

    #[tokio::test]
    async fn desktop_action_leases_the_sessions_box_once_and_posts_the_action() {
        let pool = MockPool::start(respond).await;
        let remote = RemoteBrowserPool::new(pool.config());
        let args = json!({ "x": 10, "y": 20, "button": null });
        let reply = remote
            .device_action(BoxKind::Desktop, "s1", "click", &args, true)
            .await
            .unwrap();
        assert_eq!(reply, DeviceReply::Json(Value::Null));
        remote
            .device_action(BoxKind::Desktop, "s1", "screen_size", &json!({}), false)
            .await
            .unwrap();
        assert_eq!(
            pool.calls(),
            [
                "POST /sessions",
                "POST /sessions/s1/desktop",
                "POST /sessions/s1/desktop"
            ]
        );
        let seen = pool.seen();
        assert_eq!(seen[0].body, json!({ "session_id": "s1", "headful": true }));
        // Nulls are left out; everything else goes to the pool unchanged.
        assert_eq!(seen[1].body, json!({ "action": "click", "x": 10, "y": 20 }));
        assert_eq!(
            seen[1].authorization.as_deref(),
            Some("Bearer test-pool-token")
        );
        assert!(remote.desktop_in_use("s1"));
        assert_eq!(remote.boxes()[0].kind, BoxKind::Desktop);
    }

    #[tokio::test]
    async fn phone_is_leased_only_when_a_phone_action_first_runs() {
        let pool = MockPool::start(respond).await;
        let remote = RemoteBrowserPool::new(pool.config());
        remote
            .device_action(BoxKind::Desktop, "s1", "screenshot", &json!({}), false)
            .await
            .unwrap();
        assert!(!remote.has_phone("s1"));
        remote
            .device_action(BoxKind::Phone, "s1", "tap", &json!({"x": 1, "y": 2}), true)
            .await
            .unwrap();
        assert!(remote.has_phone("s1"));
        assert_eq!(
            pool.calls()[2..],
            ["POST /sessions", "POST /sessions/s1/phone"]
        );
        assert_eq!(
            pool.seen()[2].body,
            json!({ "session_id": "s1", "kind": "phone" })
        );
        assert_eq!(
            pool.seen()[3].body,
            json!({ "action": "tap", "x": 1, "y": 2 })
        );

        let boxes = remote.boxes();
        assert_eq!(boxes.len(), 2, "one desktop and one phone for one session");
        assert_eq!(
            (boxes[0].kind, boxes[1].kind),
            (BoxKind::Desktop, BoxKind::Phone)
        );
        assert_eq!(boxes[1].vnc_view_url, "http://pool.test/phone-view/1");

        assert!(remote.release_phone("s1").await);
        assert!(!remote.release_phone("s1").await);
        assert_eq!(
            pool.calls().last().unwrap(),
            "DELETE /sessions/s1?kind=phone"
        );
        assert!(remote.has_lease("s1"), "the desktop lease is untouched");
    }

    #[tokio::test]
    async fn a_screenshot_comes_back_as_png_bytes() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // The shared mock only speaks JSON, so serve the PNG by hand.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let mut raw = vec![0u8; 8192];
                let read = stream.read(&mut raw).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&raw[..read]).to_string();
                let (kind, body): (&str, Vec<u8>) = if head.starts_with("POST /sessions ") {
                    ("application/json", lease_json(1).to_string().into_bytes())
                } else {
                    ("image/png", b"\x89PNG\r\n\x1a\nfake".to_vec())
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\
                     connection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&body).await;
            }
        });
        let remote = RemoteBrowserPool::new(super::super::mock::config(&url));
        let reply = remote
            .device_action(BoxKind::Desktop, "s1", "screenshot", &json!({}), false)
            .await
            .unwrap();
        assert_eq!(reply, DeviceReply::Png(b"\x89PNG\r\n\x1a\nfake".to_vec()));
    }

    #[tokio::test]
    async fn takeover_blocks_only_changing_actions_on_only_that_box() {
        let pool = MockPool::start(respond).await;
        let remote = RemoteBrowserPool::new(pool.config());
        let tap = json!({"x": 1, "y": 2});
        for kind in [BoxKind::Desktop, BoxKind::Phone] {
            assert_eq!(
                remote.take_over_box(kind, "s1", false),
                Err(TakeoverRefused::NoLease),
                "no box yet"
            );
            remote
                .device_action(kind, "s1", "screenshot", &json!({}), false)
                .await
                .unwrap();
        }
        let takeover = remote.take_over_box(BoxKind::Phone, "s1", false).unwrap();
        assert_eq!(takeover.vnc_url, "http://pool.test/phone/1");
        assert!(remote.box_operator_control(BoxKind::Phone, "s1"));
        assert!(!remote.box_operator_control(BoxKind::Desktop, "s1"));
        assert!(!remote.operator_control("s1"), "browser tools keep working");

        let before = pool.calls().len();
        let blocked = remote
            .device_action(BoxKind::Phone, "s1", "tap", &tap, true)
            .await
            .unwrap_err();
        assert!(blocked.starts_with("phone_operator_control:"), "{blocked}");
        assert_eq!(pool.calls().len(), before, "nothing was sent");
        // Looking is still allowed, and the desktop is not paused.
        remote
            .device_action(BoxKind::Phone, "s1", "screenshot", &json!({}), false)
            .await
            .unwrap();
        remote
            .device_action(BoxKind::Desktop, "s1", "click", &tap, true)
            .await
            .unwrap();
        let listed = remote.boxes();
        assert!(!listed[0].operator_control && listed[1].operator_control);

        assert!(remote.release_takeover_box(BoxKind::Phone, "s1"));
        remote
            .device_action(BoxKind::Phone, "s1", "tap", &tap, true)
            .await
            .unwrap();

        // The desktop takeover is the browser's own lock.
        remote.take_over_box(BoxKind::Desktop, "s1", false).unwrap();
        assert!(remote.operator_control("s1"));
        let blocked = remote
            .device_action(BoxKind::Desktop, "s1", "type", &json!({"text": "x"}), true)
            .await
            .unwrap_err();
        assert!(
            blocked.starts_with("desktop_operator_control:"),
            "{blocked}"
        );
        assert!(!remote.release_takeover_box(BoxKind::Phone, "other"));
    }

    #[tokio::test]
    async fn a_lapsed_phone_takeover_hands_the_phone_back() {
        let pool = MockPool::start(respond).await;
        let now = Arc::new(Mutex::new(chrono::Utc::now()));
        let read = now.clone();
        let remote = RemoteBrowserPool::new(pool.config())
            .with_clock(Arc::new(move || *read.lock().unwrap()));
        remote
            .device_action(BoxKind::Phone, "s1", "screenshot", &json!({}), false)
            .await
            .unwrap();
        remote.take_over_box(BoxKind::Phone, "s1", false).unwrap();
        // A heartbeat extends a takeover that is still running.
        *now.lock().unwrap() += chrono::Duration::seconds(60);
        remote.take_over_box(BoxKind::Phone, "s1", true).unwrap();
        *now.lock().unwrap() += chrono::Duration::seconds(100);
        assert!(remote.box_operator_control(BoxKind::Phone, "s1"));

        *now.lock().unwrap() += chrono::Duration::seconds(21);
        assert!(!remote.box_operator_control(BoxKind::Phone, "s1"));
        assert_eq!(remote.boxes()[0].operator_control_expires_at, None);
        // A late heartbeat must not take the phone again: the agent has it.
        assert_eq!(
            remote.take_over_box(BoxKind::Phone, "s1", true),
            Err(TakeoverRefused::Lapsed)
        );
        assert!(!remote.box_operator_control(BoxKind::Phone, "s1"));
        // Nor one after a hand back; a plain takeover still works.
        remote.take_over_box(BoxKind::Phone, "s1", false).unwrap();
        assert!(remote.release_takeover_box(BoxKind::Phone, "s1"));
        assert_eq!(
            remote.take_over_box(BoxKind::Phone, "s1", true),
            Err(TakeoverRefused::Lapsed)
        );
        assert_eq!(
            remote.take_over_box(BoxKind::Phone, "nobody", true),
            Err(TakeoverRefused::NoLease)
        );
    }

    #[tokio::test]
    async fn pool_failures_keep_their_stable_first_word() {
        for (status, code, word) in [
            (
                400,
                "invalid_action",
                "phone_invalid_request: invalid_action: nope",
            ),
            (
                409,
                "unicode_ime_inactive",
                "phone_invalid_request: unicode_ime_inactive: nope",
            ),
            (
                413,
                "apk_too_large",
                "phone_invalid_request: apk_too_large: nope",
            ),
            (
                422,
                "launch_failed",
                "phone_action_failed: launch_failed: nope",
            ),
            (502, "bad_output", "phone_action_failed: bad_output: nope"),
            (
                504,
                "action_timeout",
                "phone_action_failed: action_timeout: nope",
            ),
            (
                503,
                "isolation_failed",
                "phone_host_unavailable: the pool refused (503 isolation_failed): nope",
            ),
        ] {
            let pool = MockPool::start(move |request| {
                if request.path == "/sessions" {
                    (201, phone_json(1))
                } else {
                    (status, error_json(code, "nope"))
                }
            })
            .await;
            let remote = RemoteBrowserPool::new(pool.config());
            let error = remote
                .device_action(BoxKind::Phone, "s1", "tap", &json!({}), true)
                .await
                .unwrap_err();
            assert_eq!(error, word);
        }
    }

    #[tokio::test]
    async fn a_phone_that_cannot_be_leased_is_host_unavailable_or_busy() {
        for (status, code, expected) in [
            (
                503,
                "phone_unavailable",
                "phone_host_unavailable: the pool refused (503 phone_unavailable): nope",
            ),
            (
                429,
                "capacity_reached",
                "phone_busy: capacity_reached: nope",
            ),
            (
                400,
                "invalid_session",
                "phone_host_unavailable: the pool refused (400 invalid_session): nope",
            ),
        ] {
            let pool = MockPool::start(move |_| (status, error_json(code, "nope"))).await;
            let remote = RemoteBrowserPool::new(pool.config());
            let error = remote
                .device_action(BoxKind::Phone, "s1", "tap", &json!({}), true)
                .await
                .unwrap_err();
            assert_eq!(error, expected);
            assert!(!remote.has_phone("s1"));
            assert_eq!(pool.calls(), ["POST /sessions"], "no action was sent");
        }
    }

    #[tokio::test]
    async fn pool_down_is_host_unavailable_for_both_kinds_without_the_address() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let remote = RemoteBrowserPool::new(super::super::mock::config(&url));
        for (kind, expected) in [
            (
                BoxKind::Desktop,
                "desktop_host_unavailable: could not connect to the browser pool",
            ),
            (
                BoxKind::Phone,
                "phone_host_unavailable: could not connect to the pool",
            ),
        ] {
            let error = remote
                .device_action(kind, "s1", "screenshot", &json!({}), false)
                .await
                .unwrap_err();
            assert_eq!(error, expected);
        }
    }

    #[tokio::test]
    async fn a_lease_the_pool_dropped_is_leased_again_and_the_action_retried_once() {
        let actions = std::sync::atomic::AtomicUsize::new(0);
        let pool = MockPool::start(move |request| {
            if request.path == "/sessions" {
                return (201, phone_json(1));
            }
            if actions.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                (404, error_json("not_found", "no live lease for session"))
            } else {
                (200, json!({ "result": { "width": 720, "height": 1280 } }))
            }
        })
        .await;
        let remote = RemoteBrowserPool::new(pool.config());
        for _ in 0..2 {
            let reply = remote
                .device_action(BoxKind::Phone, "s1", "screen_size", &json!({}), false)
                .await
                .unwrap();
            assert_eq!(
                reply,
                DeviceReply::Json(json!({ "width": 720, "height": 1280 }))
            );
        }
        assert_eq!(
            pool.calls(),
            [
                "POST /sessions",
                "POST /sessions/s1/phone",
                "POST /sessions/s1/phone",
                "POST /sessions",
                "POST /sessions/s1/phone",
            ]
        );
    }

    #[tokio::test]
    async fn a_phone_the_pool_already_holds_is_adopted() {
        let pool = MockPool::start(|request| match request.path.as_str() {
            "/sessions" => (409, error_json("session_exists", "already leased")),
            path if path.contains("/renew") => (200, phone_json(7)),
            _ => (200, json!({ "result": null })),
        })
        .await;
        let remote = RemoteBrowserPool::new(pool.config());
        remote
            .device_action(BoxKind::Phone, "s1", "key", &json!({"key": "home"}), true)
            .await
            .unwrap();
        assert_eq!(
            pool.calls(),
            [
                "POST /sessions",
                "POST /sessions/s1/renew?kind=phone",
                "POST /sessions/s1/phone"
            ]
        );
        assert_eq!(
            remote.boxes()[0].vnc_view_url,
            "http://pool.test/phone-view/7"
        );
    }

    #[tokio::test]
    async fn upkeep_gives_idle_device_boxes_back_but_never_one_the_operator_or_a_browser_holds() {
        let pool = MockPool::start(respond).await;
        let remote = RemoteBrowserPool::new(pool.config());
        for session in ["idle", "watched", "browsing"] {
            for kind in [BoxKind::Desktop, BoxKind::Phone] {
                remote
                    .device_action(kind, session, "screenshot", &json!({}), false)
                    .await
                    .unwrap();
            }
        }
        remote
            .take_over_box(BoxKind::Phone, "watched", false)
            .unwrap();
        remote
            .take_over_box(BoxKind::Desktop, "watched", false)
            .unwrap();

        // Nothing is idle yet.
        remote
            .maintain_devices(Duration::from_secs(900), Duration::MAX, |_| false)
            .await;
        assert_eq!(remote.boxes().len(), 6);

        remote
            .maintain_devices(Duration::ZERO, Duration::MAX, |session| {
                session == "browsing"
            })
            .await;
        let left: Vec<(String, BoxKind)> = remote
            .boxes()
            .into_iter()
            .map(|leased| (leased.session_id, leased.kind))
            .collect();
        assert_eq!(
            left,
            [
                ("browsing".to_string(), BoxKind::Desktop),
                ("watched".to_string(), BoxKind::Desktop),
                ("watched".to_string(), BoxKind::Phone),
            ]
        );
        assert!(
            !remote.desktop_in_use("browsing"),
            "the browser backend owns that box again"
        );
        assert!(remote.desktop_in_use("watched"));
        let calls = pool.calls();
        assert!(calls.contains(&"DELETE /sessions/idle".to_string()));
        assert!(calls.contains(&"DELETE /sessions/idle?kind=phone".to_string()));
        assert!(calls.contains(&"DELETE /sessions/browsing?kind=phone".to_string()));
        assert!(!calls.contains(&"DELETE /sessions/browsing".to_string()));
    }

    #[tokio::test]
    async fn upkeep_renews_device_leases_that_are_about_to_end() {
        let pool = MockPool::start(|request| {
            let soon = (chrono::Utc::now() + chrono::Duration::seconds(30)).to_rfc3339();
            let phone = request.body["kind"] == "phone" || request.path.contains("kind=phone");
            let mut lease = if phone { phone_json(1) } else { lease_json(1) };
            if !request.path.contains("/renew") {
                lease["expires_at"] = json!(soon);
            }
            match request.path.as_str() {
                path if path.ends_with("/desktop") || path.ends_with("/phone") => {
                    (200, json!({ "result": null }))
                }
                _ => (200, lease),
            }
        })
        .await;
        let remote = RemoteBrowserPool::new(pool.config());
        for kind in [BoxKind::Desktop, BoxKind::Phone] {
            remote
                .device_action(kind, "s1", "screenshot", &json!({}), false)
                .await
                .unwrap();
        }
        let idle = Duration::from_secs(900);
        remote
            .maintain_devices(idle, Duration::MAX, |_| false)
            .await;
        remote
            .maintain_devices(idle, Duration::MAX, |_| false)
            .await;
        let renewals: Vec<String> = pool
            .calls()
            .into_iter()
            .filter(|call| call.contains("/renew"))
            .collect();
        assert_eq!(
            renewals,
            [
                "POST /sessions/s1/renew?kind=phone",
                "POST /sessions/s1/renew"
            ],
            "each lease is renewed once, then it is no longer about to end"
        );
    }

    #[tokio::test]
    async fn release_all_gives_phones_back_too() {
        let pool = MockPool::start(respond).await;
        let remote = RemoteBrowserPool::new(pool.config());
        for kind in [BoxKind::Desktop, BoxKind::Phone] {
            remote
                .device_action(kind, "s1", "screenshot", &json!({}), false)
                .await
                .unwrap();
        }
        remote.release_all().await;
        assert!(remote.boxes().is_empty());
        assert!(!remote.desktop_in_use("s1"));
        let calls = pool.calls();
        assert!(calls.contains(&"DELETE /sessions/s1".to_string()));
        assert!(calls.contains(&"DELETE /sessions/s1?kind=phone".to_string()));
    }

    /// The handlers below reach the client under test from inside the pool.
    type Shared = Arc<Mutex<Option<Arc<RemoteBrowserPool>>>>;

    #[tokio::test]
    async fn a_takeover_that_lands_while_the_box_is_being_leased_refuses_the_action() {
        // While this call's lease request is at the pool, a browser tool of
        // the same session gets the lease and the operator takes the box over.
        let shared: Shared = Arc::default();
        let inside = shared.clone();
        let pool = MockPool::start(move |request| {
            if request.path == "/sessions" {
                let remote = inside.lock().unwrap().clone().unwrap();
                remote.store("s1", serde_json::from_value(lease_json(1)).unwrap());
                remote.take_over("s1", false).unwrap();
                return (201, lease_json(1));
            }
            (200, json!({ "result": null }))
        })
        .await;
        let remote = Arc::new(RemoteBrowserPool::new(pool.config()));
        *shared.lock().unwrap() = Some(remote.clone());
        let blocked = remote
            .device_action(BoxKind::Desktop, "s1", "type", &json!({"text": "x"}), true)
            .await
            .unwrap_err();
        assert!(
            blocked.starts_with("desktop_operator_control:"),
            "{blocked}"
        );
        assert_eq!(pool.calls(), ["POST /sessions"], "nothing was typed");
        assert!(remote.operator_control("s1"), "the takeover is still on");
    }

    #[tokio::test]
    async fn a_takeover_survives_a_dropped_lease_and_the_action_is_not_retried() {
        for kind in [BoxKind::Desktop, BoxKind::Phone] {
            // The operator takes the box over while the action waits at the
            // pool, and the pool then says the lease is gone.
            let shared: Shared = Arc::default();
            let inside = shared.clone();
            let pool = MockPool::start(move |request| {
                let phone = request.body["kind"] == "phone" || request.path.contains("kind=phone");
                if request.path == "/sessions" {
                    return (201, if phone { phone_json(1) } else { lease_json(1) });
                }
                if request.body["action"] == "tap" {
                    let remote = inside.lock().unwrap().clone().unwrap();
                    remote.take_over_box(kind, "s1", false).unwrap();
                    return (404, error_json("not_found", "no live lease for session"));
                }
                (200, json!({ "result": null }))
            })
            .await;
            let remote = Arc::new(RemoteBrowserPool::new(pool.config()));
            *shared.lock().unwrap() = Some(remote.clone());
            let blocked = remote
                .device_action(kind, "s1", "tap", &json!({}), true)
                .await
                .unwrap_err();
            let word = format!("{}_operator_control:", kind.as_str());
            assert!(blocked.starts_with(&word), "{blocked}");
            let taps = pool
                .seen()
                .iter()
                .filter(|request| request.body["action"] == "tap")
                .count();
            assert_eq!(taps, 1, "the action was not sent again");
            assert!(
                remote.box_operator_control(kind, "s1"),
                "the fresh lease is still the operator's"
            );
        }
    }

    #[tokio::test]
    async fn an_action_waits_its_turn_here_and_a_takeover_meanwhile_stops_it() {
        for kind in [BoxKind::Desktop, BoxKind::Phone] {
            let pool = MockPool::start(respond).await;
            let remote = Arc::new(RemoteBrowserPool::new(pool.config()));
            remote
                .device_action(kind, "s1", "screenshot", &json!({}), false)
                .await
                .unwrap();
            let tap_count = |pool: &MockPool| {
                pool.seen()
                    .iter()
                    .filter(|request| request.body["action"] == "tap")
                    .count()
            };
            // Another action of this box is running at the pool.
            let queue = remote.box_queue(kind, "s1");
            let running = queue.lock().await;
            let waiting = {
                let remote = remote.clone();
                tokio::spawn(async move {
                    remote
                        .device_action(kind, "s1", "tap", &json!({}), true)
                        .await
                })
            };
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(tap_count(&pool), 0, "the tap is not sent while it waits");
            // A different box is not held up.
            remote
                .device_action(kind, "s2", "tap", &json!({}), true)
                .await
                .unwrap();
            assert_eq!(tap_count(&pool), 1);

            remote.take_over_box(kind, "s1", false).unwrap();
            drop(running);
            let blocked = waiting.await.unwrap().unwrap_err();
            let word = format!("{}_operator_control:", kind.as_str());
            assert!(blocked.starts_with(&word), "{blocked}");
            assert_eq!(
                tap_count(&pool),
                1,
                "the waiting tap never reached the pool"
            );

            // Handed back, the queue is free again.
            assert!(remote.release_takeover_box(kind, "s1"));
            remote
                .device_action(kind, "s1", "tap", &json!({}), true)
                .await
                .unwrap();
            assert_eq!(tap_count(&pool), 2);
        }
    }

    #[tokio::test]
    async fn an_older_pool_is_refused_clearly_and_never_ends_a_takeover() {
        // An older pool: `kind` is ignored (a desktop box comes back) and
        // there are no action routes.
        let pool = MockPool::start(|request| {
            if request.path == "/sessions" {
                (201, lease_json(1))
            } else if request.path.ends_with("/renew") {
                (200, lease_json(2))
            } else {
                (404, error_json("not_found", "no such endpoint"))
            }
        })
        .await;
        let remote = RemoteBrowserPool::new(pool.config());
        let error = remote
            .device_action(BoxKind::Phone, "s1", "screenshot", &json!({}), false)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            "phone_host_unavailable: the pool does not lease phones (it answered with a desktop \
             box); update the pool"
        );
        assert!(
            !remote.has_phone("s1"),
            "a desktop box is never kept as a phone"
        );
        assert!(remote.boxes().is_empty());

        // The session's real desktop box, taken over by the operator.
        remote.lease("s1").await.unwrap();
        remote.take_over("s1", false).unwrap();
        let before = pool.calls().len();
        let error = remote
            .device_action(BoxKind::Desktop, "s1", "screenshot", &json!({}), false)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            "desktop_host_unavailable: the pool has no desktop actions; update the pool"
        );
        assert_eq!(
            pool.calls()[before..],
            ["POST /sessions/s1/desktop"],
            "no re-lease, no retry"
        );
        assert!(remote.operator_control("s1"), "the takeover is untouched");
    }

    #[tokio::test]
    async fn device_boxes_go_back_after_the_sessions_last_turn() {
        let pool = MockPool::start(respond).await;
        let remote = RemoteBrowserPool::new(pool.config());
        let idle = Duration::from_secs(900);
        for session in ["done", "working", "again"] {
            for kind in [BoxKind::Desktop, BoxKind::Phone] {
                remote
                    .device_action(kind, session, "screenshot", &json!({}), false)
                    .await
                    .unwrap();
            }
        }
        remote.device_turn_finished("done");
        remote.device_turn_finished("again");
        remote.device_turn_started("again");
        remote.device_turn_finished("no-boxes");
        // Inside the window nothing is given back.
        remote
            .maintain_devices(idle, Duration::from_secs(300), |_| false)
            .await;
        assert_eq!(remote.boxes().len(), 6);
        // Past it, only the session whose turn ended and did not restart.
        remote
            .maintain_devices(idle, Duration::ZERO, |_| false)
            .await;
        let left: Vec<String> = remote.boxes().into_iter().map(|b| b.session_id).collect();
        assert_eq!(left, ["again", "again", "working", "working"]);
        let deletes: Vec<String> = pool
            .calls()
            .into_iter()
            .filter(|call| call.starts_with("DELETE"))
            .collect();
        assert_eq!(
            deletes,
            ["DELETE /sessions/done?kind=phone", "DELETE /sessions/done"]
        );
        assert!(
            lock(&remote.devices.turn_ended).is_empty(),
            "no mark is kept"
        );
        let mut queues: Vec<String> = lock(&remote.devices.queues)
            .keys()
            .map(|(_, session_id)| session_id.clone())
            .collect();
        queues.sort();
        queues.dedup();
        assert_eq!(
            queues,
            ["again", "working"],
            "queues of released boxes are dropped"
        );
    }

    #[tokio::test]
    async fn a_full_pool_is_busy_for_the_desktop_too_and_addresses_are_not_shown() {
        let pool = MockPool::start(|request| {
            if request.path == "/sessions" && request.body["session_id"] == "full" {
                (429, error_json("capacity_reached", "all 4 boxes are leased"))
            } else if request.path == "/sessions" {
                (201, lease_json(1))
            } else {
                (
                    503,
                    error_json(
                        "isolation_failed",
                        "boxes can reach 100.64.1.2:8765, 192.168.5.2:7790 and pool-host:22 see http://10.0.0.1/x",
                    ),
                )
            }
        })
        .await;
        let remote = RemoteBrowserPool::new(pool.config());
        let busy = remote
            .device_action(BoxKind::Desktop, "full", "screenshot", &json!({}), false)
            .await
            .unwrap_err();
        assert!(busy.starts_with("desktop_busy: "), "{busy}");
        let failing = remote
            .device_action(BoxKind::Desktop, "s1", "screenshot", &json!({}), false)
            .await
            .unwrap_err();
        assert_eq!(
            failing,
            "desktop_host_unavailable: the pool refused (503 isolation_failed): boxes can reach \
             [address], [address] and [address] see [url]"
        );
    }

    #[tokio::test]
    async fn shutdown_gives_phones_back_at_once_and_within_the_bound() {
        // A pool that accepts connections and never answers.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let stuck = RemoteBrowserPool::new(super::super::mock::config(&url));
        for session in ["a", "b", "c", "d"] {
            stuck.store_phone(session, parse_phone(phone_json(1)).ok().unwrap());
        }
        let held = tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                open.push(stream);
            }
        });
        let started = Instant::now();
        stuck.release_all().await;
        // One at a time this would be four call timeouts (40 s).
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "four silent releases took {:?}",
            started.elapsed()
        );
        assert!(stuck.boxes().is_empty());
        held.abort();
    }

    /// An RFC 3339 time `seconds` from now (negative for the past).
    fn from_now(seconds: i64) -> String {
        (chrono::Utc::now() + chrono::Duration::seconds(seconds)).to_rfc3339()
    }

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn ends_within_is_true_for_a_time_already_past() {
        assert!(ends_within(&from_now(-3600), MINUTE));
    }

    #[test]
    fn ends_within_is_true_inside_the_window() {
        assert!(ends_within(&from_now(30), MINUTE));
    }

    #[test]
    fn ends_within_is_false_beyond_the_window() {
        assert!(!ends_within(&from_now(3600), MINUTE));
    }

    #[test]
    fn ends_within_is_true_for_an_unreadable_time() {
        assert!(ends_within("not a date", MINUTE));
        assert!(ends_within("", MINUTE));
    }

    #[test]
    fn ends_within_reads_a_non_utc_offset() {
        let offset = chrono::FixedOffset::east_opt(2 * 3600).expect("valid offset");
        let far = (chrono::Utc::now() + chrono::Duration::days(365))
            .with_timezone(&offset)
            .to_rfc3339();
        assert!(far.ends_with("+02:00"), "{far}");
        assert!(!ends_within(&far, MINUTE));
    }
}
