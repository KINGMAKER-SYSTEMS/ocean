//! Alerts on a connected device that is locked or shows something else.
//!
//! When a question has waited for a moment, Ocean calls the push service of the
//! device's browser. The call is empty, so that company learns that the device got
//! an alert and nothing about the work. The page that it wakes (`public/sw.js` of
//! the web app) asks this Ocean what waits.
//!
//! Which questions wait is what `GET /v1/running` says, and when to look is what
//! the `Notification` hooks hear.

#[cfg(test)]
mod tests;

use std::{collections::HashMap, sync::LazyLock, time::Duration};

use async_trait::async_trait;
use axum::{
    extract::State,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    Extension, Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, TimeDelta, Utc};
use futures::future::join_all;
use reqwest::{redirect::Policy, Method, Request, Url};
use ring::{
    rand::SystemRandom,
    signature::{EcdsaKeyPair, KeyPair as _, ECDSA_P256_SHA256_FIXED_SIGNING},
};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::time::Instant;

use super::{
    routes::{fields, Body, Reply},
    DeviceCaller, Devices,
};
use crate::{room_agent_authority::ApiError, running, AppState};

/// A question that is answered sooner alerts nobody.
const PATIENCE: Duration = Duration::from_secs(10);
/// Between two alerts, however much is asked.
const PAUSE: Duration = Duration::from_secs(60);
/// Between two tests of one device.
const TEST_PAUSE: Duration = Duration::from_secs(10);
/// What stays wrong is logged this often.
const LOG_AGAIN: Duration = Duration::from_secs(60 * 60);

/// Whom a push service can write to about Ocean's alerts.
const CONTACT: &str = "https://github.com/KINGMAKER-SYSTEMS/ocean";
const MAX_ENDPOINT_CHARS: usize = 1024;
/// The push services of the browsers: Apple and Microsoft, which use many names,
const FAMILIES: [&str; 2] = ["push.apple.com", "notify.windows.com"];
/// and Google and Mozilla.
const HOSTS: [&str; 2] = ["fcm.googleapis.com", "updates.push.services.mozilla.com"];

/// Where a browser takes alerts. Ocean calls no other address, whatever a device
/// says or the list has.
fn endpoint(text: &str) -> Option<Url> {
    let url = Url::parse(text).ok()?;
    let host = url.host_str()?;
    let in_family = |family: &str| {
        host.strip_suffix(family)
            .is_some_and(|start| start.is_empty() || start.ends_with('.'))
    };
    let known = HOSTS.contains(&host) || FAMILIES.into_iter().any(in_family);
    let plain = url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none();
    // The browser gives it in its final form. Another one hides something.
    let fits = url.as_str() == text && text.len() <= MAX_ENDPOINT_CHARS;
    (known && plain && fits).then_some(url)
}

/// What Ocean signs its alerts with. A browser takes alerts only from the key that
/// it subscribed with, so another key ends every subscription.
pub(super) struct Key(EcdsaKeyPair);

impl Key {
    pub(super) fn make() -> Vec<u8> {
        let algorithm = &ECDSA_P256_SHA256_FIXED_SIGNING;
        let key = EcdsaKeyPair::generate_pkcs8(algorithm, &SystemRandom::new());
        key.expect("the system has random numbers").as_ref().into()
    }

    pub(super) fn read(saved: &[u8]) -> Option<Self> {
        let algorithm = &ECDSA_P256_SHA256_FIXED_SIGNING;
        let key = EcdsaKeyPair::from_pkcs8(algorithm, saved, &SystemRandom::new());
        key.ok().map(Self)
    }

    fn public(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0.public_key())
    }

    /// Who sends the alert, for one push service (RFC 8292).
    fn token(&self, audience: &str, now: DateTime<Utc>) -> String {
        let part = |value: Value| URL_SAFE_NO_PAD.encode(value.to_string());
        let ends_at = now + TimeDelta::hours(12);
        let claims = json!({ "aud": audience, "exp": ends_at.timestamp(), "sub": CONTACT });
        let head = part(json!({ "typ": "JWT", "alg": "ES256" }));
        let signed = format!("{head}.{}", part(claims));
        let signature = self.0.sign(&SystemRandom::new(), signed.as_bytes());
        let signature = signature.expect("the system has random numbers");
        format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature))
    }

    /// An alert says nothing. The service drops it if the device stays away for ten
    /// minutes, and keeps only the last one.
    fn alert(&self, endpoint: Url, now: DateTime<Utc>) -> Request {
        let token = self.token(&endpoint.origin().ascii_serialization(), now);
        let sender = format!("vapid t={token}, k={}", self.public());
        let mut sender = HeaderValue::try_from(sender).expect("base64 can be a header");
        sender.set_sensitive(true);
        let mut alert = Request::new(Method::POST, endpoint);
        *alert.headers_mut() = HeaderMap::from_iter([
            (header::AUTHORIZATION, sender),
            // Some services refuse a request that does not say so.
            (header::CONTENT_LENGTH, HeaderValue::from_static("0")),
            ("ttl".parse().unwrap(), HeaderValue::from_static("600")),
            ("urgency".parse().unwrap(), HeaderValue::from_static("high")),
            (
                "topic".parse().unwrap(),
                HeaderValue::from_static("ocean-waiting"),
            ),
        ]);
        alert
    }
}

/// The way to the push services. Tests put another in its place.
#[async_trait]
pub(super) trait Push: Send + Sync {
    /// The answer to an alert, if there is one.
    async fn send(&self, alert: Request) -> Option<StatusCode>;
}

pub(super) struct Internet;

#[async_trait]
impl Push for Internet {
    async fn send(&self, alert: Request) -> Option<StatusCode> {
        static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
            let client = reqwest::Client::builder()
                .https_only(true)
                .no_proxy()
                .redirect(Policy::none())
                .timeout(Duration::from_secs(10));
            client.build().expect("a client without a proxy")
        });
        Some(CLIENT.execute(alert).await.ok()?.status())
    }
}

/// What became of an alert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Sent,
    /// The browser takes no more alerts at this address.
    Ended,
    Refused,
    /// The service has too much to do.
    Busy,
    Unreachable,
}

impl Outcome {
    fn of(answer: Option<StatusCode>) -> Self {
        match answer.map(|status| status.as_u16()) {
            Some(200..=299) => Self::Sent,
            Some(404 | 410) => Self::Ended,
            Some(429 | 500..=599) => Self::Busy,
            Some(_) => Self::Refused,
            None => Self::Unreachable,
        }
    }
}

impl Devices {
    fn alert_key(&self) -> Result<Key, ApiError> {
        self.list.alert_key().ok_or_else(|| {
            ApiError::service_unavailable("alert_key_unreadable").saying(
                "Ocean cannot read its key for alerts, so it sends none. Its log names the file.",
            )
        })
    }

    /// The connected devices with alerts on, and where to call them.
    fn with_alerts(&self) -> Vec<(String, Url)> {
        let devices = self.list.connected(Utc::now()).unwrap_or_default();
        let devices = devices.into_iter();
        devices
            .filter_map(|device| Some((device.id, endpoint(&device.alerts?)?)))
            .collect()
    }

    async fn alert(&self, to: Url) -> Result<Outcome, ApiError> {
        let alert = self.alert_key()?.alert(to.clone(), Utc::now());
        let outcome = Outcome::of(self.push.send(alert).await);
        if outcome == Outcome::Ended {
            // The device can have sent a new one meanwhile, and that one stays.
            let _ = self.list.forget_alerts(to.as_str(), Utc::now());
        }
        Ok(outcome)
    }

    fn may_test(&self, id: &str) -> Result<(), ApiError> {
        let (now, tests) = (Instant::now(), &mut self.live().tests);
        tests.retain(|_, at| now.duration_since(*at) < TEST_PAUSE);
        if tests.contains_key(id) {
            return Err(ApiError::conflict("just_tested")
                .saying("A test alert is on its way. Wait ten seconds before the next one."));
        }
        tests.insert(id.to_string(), now);
        Ok(())
    }
}

/// Alerts the devices for as long as this Ocean's door is open. Behind a closed one
/// a device could not even ask what waits.
pub(super) async fn watch(state: AppState) {
    let mut somebody_needed = state.runtime.somebody_needed();
    let mut rounds = Rounds::default();
    loop {
        let next = rounds.look(&state).await;
        let time = async {
            match next {
                Some(next) => tokio::time::sleep_until(next).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = somebody_needed.changed() => {}
            () = time => {}
        }
    }
}

/// Alerts go to all devices at the same time, so one pause is enough for them all.
#[derive(Default)]
struct Rounds {
    /// The questions that wait, and when each is worth an alert. None once it had
    /// one.
    questions: HashMap<String, Option<Instant>>,
    last: Option<Instant>,
    /// The devices whose service was busy. They get one more try.
    again: Vec<String>,
    logged: HashMap<&'static str, Instant>,
}

impl Rounds {
    /// Send what is due, and say when to look again if nothing happens before.
    async fn look(&mut self, state: &AppState) -> Option<Instant> {
        let now = Instant::now();
        let Ok(waiting) = running::questions(state).await else {
            return Some(now + PATIENCE);
        };
        self.questions.retain(|id, _| waiting.contains(id));
        for id in waiting {
            self.questions.entry(id).or_insert(Some(now + PATIENCE));
        }
        if self.questions.values().all(Option::is_some) {
            self.again.clear();
        }

        let mut open_at = self.last.map_or(now, |last| last + PAUSE);
        let is_due = |due: &Option<Instant>| due.is_some_and(|due| due <= now);
        let news = self.questions.values().any(is_due);
        if open_at <= now && (news || !self.again.is_empty()) {
            let again = std::mem::take(&mut self.again);
            let mut devices = state.devices.with_alerts();
            if news {
                let told = self.questions.values_mut().filter(|due| is_due(due));
                told.for_each(|due| *due = None);
            } else {
                devices.retain(|(id, _)| again.contains(id));
            }
            if !devices.is_empty() {
                self.last = Some(now);
                open_at = now + PAUSE;
            }
            let busy = self.send(&state.devices, devices).await;
            if news {
                self.again = busy;
            }
        }
        let due = self.questions.values().flatten().min().copied();
        let next = due
            .into_iter()
            .chain((!self.again.is_empty()).then_some(now));
        next.min().map(|at| at.max(open_at))
    }

    /// The devices whose service was busy.
    async fn send(&mut self, devices: &Devices, to: Vec<(String, Url)>) -> Vec<String> {
        let sent = to
            .into_iter()
            .map(|(id, endpoint)| async { (id, devices.alert(endpoint).await) });
        let mut busy = Vec::new();
        for (id, outcome) in join_all(sent).await {
            match outcome {
                Ok(Outcome::Busy) => busy.push(id),
                Ok(Outcome::Refused) => self.warn(
                    "a push service refused an alert for a connected device; check this \
                     computer's clock",
                ),
                Ok(Outcome::Unreachable) => self.warn(
                    "an alert for a connected device was not sent; the push service cannot be \
                     reached",
                ),
                Ok(Outcome::Sent | Outcome::Ended) | Err(_) => {}
            }
        }
        busy
    }

    fn warn(&mut self, what: &'static str) {
        let now = Instant::now();
        let logged = self.logged.get(what);
        if logged.is_none_or(|at| now.duration_since(*at) >= LOG_AGAIN) {
            self.logged.insert(what, now);
            tracing::warn!("{what}");
        }
    }
}

// The routes of the door. Each is about the device that asks.

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Subscription {
    endpoint: String,
}

/// Whether alerts are on, and the key that the browser has to know. No answer has
/// the endpoint.
pub(super) async fn show(
    State(state): State<AppState>,
    Extension(caller): Extension<DeviceCaller>,
) -> Reply {
    let key = state.devices.alert_key()?.public();
    let mut on = state.devices.with_alerts().into_iter();
    let on = on.any(|(id, _)| id == caller.id);
    Ok(Json(json!({ "ok": true, "on": on, "key": key })))
}

pub(super) async fn turn_on(
    State(state): State<AppState>,
    Extension(caller): Extension<DeviceCaller>,
    body: Body<Subscription>,
) -> Reply {
    let text = fields(body)?.endpoint;
    let Some(endpoint) = endpoint(&text) else {
        return Err(ApiError::bad_request("unknown_push_service")
            .saying("Ocean does not know the service that brings alerts to this browser."));
    };
    // The web app sends it at every start.
    if !state
        .devices
        .with_alerts()
        .contains(&(caller.id.clone(), endpoint))
    {
        let list = &state.devices.list;
        list.set_alerts(&caller.id, Some(text), Utc::now())?;
    }
    Ok(Json(json!({ "ok": true })))
}

pub(super) async fn turn_off(
    State(state): State<AppState>,
    Extension(caller): Extension<DeviceCaller>,
) -> Reply {
    let list = &state.devices.list;
    list.set_alerts(&caller.id, None, Utc::now())?;
    Ok(Json(json!({ "ok": true })))
}

pub(super) async fn test(
    State(state): State<AppState>,
    Extension(caller): Extension<DeviceCaller>,
) -> Reply {
    let mut devices = state.devices.with_alerts().into_iter();
    let Some((_, endpoint)) = devices.find(|(id, _)| *id == caller.id) else {
        return Err(alerts_off());
    };
    state.devices.may_test(&caller.id)?;
    match state.devices.alert(endpoint).await? {
        Outcome::Sent => Ok(Json(json!({ "ok": true }))),
        Outcome::Ended => Err(alerts_off()),
        Outcome::Refused => Err(ApiError::service_unavailable("alert_refused").saying(
            "The service that brings alerts to this device refused this one. Check the clock of \
             the computer that Ocean runs on.",
        )),
        Outcome::Busy => Err(ApiError::service_unavailable("push_service_busy").saying(
            "The service that brings alerts to this device is busy. Try again in a minute.",
        )),
        Outcome::Unreachable => Err(ApiError::service_unavailable("push_service_unreachable")
            .saying(
                "Ocean cannot reach the service that brings alerts to this device. Check the \
                 internet connection of the computer that Ocean runs on.",
            )),
    }
}

fn alerts_off() -> ApiError {
    ApiError::conflict("alerts_off").saying("Alerts are off on this device. Turn them on first.")
}
