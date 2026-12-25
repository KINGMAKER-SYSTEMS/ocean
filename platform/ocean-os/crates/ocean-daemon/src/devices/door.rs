//! The door for connected devices: a port of its own that this computer's
//! Tailscale leads to. It is closed until the owner opens it.
//!
//! A request passes two checks. [`from_this_person`] is about the network: it
//! was sent to this computer's address by someone signed in as the owner. That is
//! enough for the web app's [`pages`]. [`connected`] is about the device: it is in
//! the list and asks for something in [`RULES`], or in [`SEND`] if it may send.
//! Only then does a handler see it, without the headers that mean something on the
//! owner's port.
//!
//! The script that connects a machine has routes of its own ([`machine`]). A
//! server need not be signed in as a person, so Tailscale is asked who it is.
//!
//! A program on this computer can call this port too and write any header. It
//! can also use the owner's port, so the door does not try to stop it.

#[cfg(test)]
pub(super) mod tests;

use std::{
    future::IntoFuture as _,
    io,
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use axum::{
    body::{Body, HttpBody as _},
    extract::{MatchedPath, Query, Request, State},
    http::{header, HeaderMap, HeaderName, Method},
    middleware::{from_fn, from_fn_with_state, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use super::{
    alerts,
    list::{write_private, LIFE},
    machine::routes::{self as machine, AtTheDoor, Said},
    routes::fields,
    tailnet::{Computer, Peer, Problem, Tailnet},
    web::{self, Web},
    DeviceCaller, Devices, Standing,
};
use crate::{
    room_agent_authority::ApiError, room_operator::OPERATOR_HEADER, stream_until, AppState,
};

/// On this computer and on the private network. If it is taken the door stays
/// closed: a phone keeps the address, and would not find another port.
const PORT: u16 = 4783;

/// A browser keeps a cookie whose name starts with `__Host-` only if it is
/// `Secure` and belongs to this one host.
const COOKIE: &str = "__Host-ocean-device";

/// What every connected device may do, as `GET /` names it: read, answer an
/// approval, stop work and get alerts. A new route is closed to devices until it is added
/// here or to [`SEND`]. None of these may start work or say something to an
/// agent.
const RULES: &[&str] = &[
    "GET /health",
    "GET /v1/identity",
    "GET /v1/me",
    "GET /v1/host",
    "GET /v1/events",
    "GET /v1/agent/events",
    "GET /v1/agent/sessions",
    "GET /v1/agent/sessions/{id}",
    "GET /v1/agent/sessions/{id}/config",
    "GET /v1/agent/history/search",
    "GET /v1/sessions",
    "GET /v1/sessions/{id}",
    "GET /v1/sessions/{id}/sync",
    "GET /v1/requests",
    "GET /v1/running",
    "GET /v1/permissions",
    "GET /v1/settings/permissions",
    "GET /v1/agents",
    "GET /v1/projects",
    "GET /v1/projects/{id}",
    "GET /v1/model",
    "GET /v1/models",
    "GET /v1/rooms/agents/{package_id}/renewal",
    "GET /v1/rooms/inbox",
    "GET /v1/rooms/changes",
    "GET /v1/rooms/persistent",
    "GET /v1/rooms/persistent/{key}",
    "GET /v1/rooms/persistent/{key}/agents",
    "GET /v1/rooms/persistent/{key}/agents/{agent_member_id}",
    "GET /v1/rooms/persistent/{key}/agents/{agent_id}/settings",
    "GET /v1/rooms/persistent/{key}/attachments",
    "GET /v1/rooms/persistent/{key}/attachments/{attachment_id}",
    "GET /v1/rooms/persistent/{key}/board",
    "GET /v1/rooms/persistent/{key}/transcript",
    "GET /v1/rooms/persistent/{key}/artifacts",
    "GET /v1/rooms/persistent/{key}/artifacts/{artifact_id}",
    "GET /v1/rooms/persistent/{key}/snapshot",
    "GET /v1/rooms/persistent/{key}/runs",
    "GET /v1/rooms/persistent/{key}/search",
    "GET /v1/rooms/persistent/{key}/prefs",
    "GET /v1/rooms/persistent/{key}/events",
    "GET /v1/rooms/persistent/{key}/read-cursor",
    "PATCH /v1/rooms/persistent/{key}/read-cursor",
    "GET /v1/devices/self/alerts",
    "PUT /v1/devices/self/alerts",
    "DELETE /v1/devices/self/alerts",
    "POST /v1/devices/self/alerts/test",
    "POST /v1/permissions/{id}/decision",
    "POST /v1/requests/{id}/cancel",
];

/// What a device needs the right to send for. It can then have any command run
/// on this computer.
const SEND: &[&str] = &[
    "POST /v1/agent/turns",
    "POST /v1/agent/sessions",
    "PATCH /v1/agent/sessions/{id}/config",
    "POST /v1/agent/sessions/{id}/messages",
    "POST /v1/agent/sessions/{id}/steer",
    "POST /v1/requests/{id}/start",
    "POST /v1/component/event",
    "POST /v1/rooms/persistent/{key}/messages",
    "POST /v1/rooms/persistent/{key}/attachments",
    "POST /api/stt",
    "POST /api/tts",
];

/// The routes of the daemon, and those that only a device has: its alerts, and two
/// that the web app has under a name of its own.
fn routes(longhouse_enabled: bool) -> Router<AppState> {
    crate::daemon_routes(longhouse_enabled)
        .route(
            "/api/stt",
            crate::with_stt_body_limit(post(crate::voice_stt)),
        )
        .route("/api/tts", post(crate::voice_tts))
        .route(
            "/v1/devices/self/alerts",
            get(alerts::show)
                .put(alerts::turn_on)
                .delete(alerts::turn_off),
        )
        .route("/v1/devices/self/alerts/test", post(alerts::test))
}

pub(crate) struct Door {
    port: u16,
    /// The folder of this one Ocean. All that the user runs share the state
    /// folder, but only the one that was told to may open the door.
    config_dir: PathBuf,
    /// The folder of a web app that takes the place of the one in this program.
    web_dir: Option<PathBuf>,
    tailnet: Arc<dyn Tailnet>,
    /// Held while the door is opened or closed, so one change follows another.
    change: tokio::sync::Mutex<()>,
    /// Held while Tailscale is asked who wants to connect a machine.
    asking: tokio::sync::Mutex<()>,
    now: Mutex<Now>,
}

#[derive(Default)]
struct Now {
    open: Option<Open>,
    /// Why the door did not open at the start, or what still leads to it after
    /// it was turned off.
    problem: Option<Problem>,
}

struct Open {
    computer: Computer,
    has_app: bool,
    closed: CancellationToken,
    serving: JoinHandle<io::Result<()>>,
}

/// What `device-door.json` says, for as long as Tailscale may lead to this door.
/// It is all that a start needs: Tailscale keeps its own settings, and may start
/// later than Ocean.
#[derive(Deserialize)]
struct Saved {
    /// This computer, as it was when the owner opened the door. None once the
    /// owner closed it.
    open: Option<Computer>,
}

impl Door {
    pub(crate) fn new(config_dir: &Path, tailnet: Arc<dyn Tailnet>) -> Self {
        Self {
            port: PORT,
            config_dir: config_dir.to_path_buf(),
            web_dir: std::env::var_os("OCEAN_WEB_DIR")
                .filter(|folder| !folder.is_empty())
                .map(PathBuf::from),
            tailnet,
            change: tokio::sync::Mutex::default(),
            asking: tokio::sync::Mutex::default(),
            now: Mutex::default(),
        }
    }

    /// Whether this Ocean has the web app. Without it a device finds only the
    /// Connect page.
    pub(crate) fn has_app(&self) -> bool {
        web::has_app(self.web_dir.as_deref())
    }

    /// Whether devices can come in, and where.
    pub(super) fn shown(&self) -> Value {
        let now = self.now();
        let computer = now.open.as_ref().map(|open| &open.computer);
        json!({
            "on": computer.is_some(),
            "address": computer.map(|computer| &computer.address),
            "sign_in": computer.and_then(|computer| computer.sign_in.as_ref()),
            "web_app": now.open.as_ref().map(|open| open.has_app),
            "problem": now.problem.map(|problem| {
                let (error, message) = problem.told();
                json!({ "error": error, "message": message })
            }),
        })
    }

    /// This computer as Tailscale names it now, and whether the door is open under
    /// that name.
    pub(super) async fn look(&self) -> Result<Value, ApiError> {
        let computer = self.tailnet.computer().await?;
        let open = &self.now().open;
        Ok(json!({
            "on": open.as_ref().is_some_and(|open| open.computer == computer),
            "address": computer.address,
            "sign_in": computer.sign_in,
        }))
    }

    /// Where a machine sees Ocean's calls come from.
    pub(super) async fn addresses(&self) -> Result<Vec<IpAddr>, ApiError> {
        Ok(self.tailnet.addresses().await?)
    }

    /// Who asks from this address to be connected as a machine. Tailscale is asked
    /// about one at a time, and only while there is a code to try, so that others in
    /// the network cannot keep it busy.
    pub(super) async fn who(
        &self,
        devices: &Devices,
        address: IpAddr,
        door: &AtTheDoor,
    ) -> Result<Peer, ApiError> {
        let _one = self.asking.lock().await;
        devices.may_knock(address)?;
        if self.tailnet.addresses().await?.contains(&address) {
            return Err(ApiError::bad_request("own_address").saying(
                "This is the computer that Ocean runs on. Paste the line on another machine.",
            ));
        }
        let peer = self.tailnet.whois(address).await?;
        let allowed = match (&peer.person, &door.sign_in) {
            (Some(person), Some(own)) => person == own,
            (Some(_), None) => true,
            (None, _) => !peer.tags.is_empty(),
        };
        if !allowed {
            devices.count_wrong(address);
            return Err(ApiError::forbidden("other_sign_in").saying(
                "This machine is signed in to Tailscale as someone else. Use the same account as \
                 on the computer that Ocean runs on, or a tag.",
            ));
        }
        Ok(peer)
    }

    /// Open the door if it was open when Ocean stopped.
    pub(crate) async fn reopen(&self, state: &AppState) {
        let _change = self.change.lock().await;
        let Some(computer) = self.saved().and_then(|saved| saved.open) else {
            return;
        };
        match self.listen().await {
            Ok(listener) => self.open(listener, computer, state).await,
            Err(problem) => self.now().problem = Some(problem),
        }
    }

    pub(super) async fn turn_on(&self, state: &AppState) -> Result<(), ApiError> {
        let _change = self.change.lock().await;
        let computer = self.tailnet.computer().await?;
        let same = |open: &Open| open.computer == computer;
        if self.now().open.as_ref().is_some_and(same) {
            return Ok(self.tailnet.lead_here(self.port).await?);
        }
        // Under another name or sign-in it serves nobody any more.
        self.close().await;
        let listener = self.listen().await?;
        // If this ends halfway, turning it off takes back what was done.
        self.save(None)?;
        self.tailnet.lead_here(self.port).await?;
        self.save(Some(&computer))?;
        self.open(listener, computer, state).await;
        Ok(())
    }

    /// Close the door, now and at the next start. If Tailscale still leads to it
    /// afterwards, the problem says why, and turning it off once more tries again.
    pub(super) async fn turn_off(&self) -> Result<(), ApiError> {
        let _change = self.change.lock().await;
        let open = self.now().open.is_some();
        if !open && self.saved().is_none() {
            // Tailscale may lead to the door of another Ocean.
            return Ok(());
        }
        let saved = self.save(None);
        self.close().await;
        saved?;
        let led_away = self.tailnet.lead_away(self.port).await;
        if led_away.is_ok() {
            // What leads to the port later on is not from this Ocean.
            let _ = std::fs::remove_file(self.file());
        }
        self.now().problem = led_away.err();
        Ok(())
    }

    /// Waits up to a second for the port. A program that Ocean starts has a copy of
    /// every socket until it runs, so also of a door that was closed just before.
    async fn listen(&self) -> Result<TcpListener, Problem> {
        let mut tries = 20;
        loop {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, self.port)).await;
            match &listener {
                Err(error) if error.kind() == io::ErrorKind::AddrInUse && tries > 0 => {
                    tries -= 1;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                _ => {
                    return listener.map_err(|error| {
                        tracing::warn!(port = self.port, %error, "the door for connected devices stays closed");
                        Problem::PortTaken
                    });
                }
            }
        }
    }

    async fn open(&self, listener: TcpListener, computer: Computer, state: &AppState) {
        let (folder, name) = (self.web_dir.clone(), short(&computer.address).to_string());
        let web = tokio::task::spawn_blocking(move || Web::load(folder.as_deref(), &name));
        let web = Arc::new(web.await.expect("the web app loads or is left out"));
        let has_app = web.has_app();
        let closed = state.shutdown.child_token();
        let checks = Checks {
            host: format!("{}:{}", computer.address, self.port),
            sign_in: computer.sign_in.clone(),
            devices: state.devices.clone(),
            web,
            closed: closed.clone(),
        };
        let app = router(routes(false), checks).with_state(state.clone());
        let serving = axum::serve(listener, app)
            .with_graceful_shutdown(closed.clone().cancelled_owned())
            .into_future();
        let alerts = alerts::watch(state.clone());
        tokio::spawn(closed.clone().run_until_cancelled_owned(alerts));
        tracing::info!(address = %computer.address, "connected devices can come in");
        *self.now() = Now {
            open: Some(Open {
                computer,
                has_app,
                closed,
                serving: tokio::spawn(serving),
            }),
            problem: None,
        };
    }

    /// Cut every connection. The port is free again when this returns.
    async fn close(&self) {
        let open = self.now().open.take();
        if let Some(open) = open {
            open.closed.cancel();
            // A request that is still being answered does not hold the port.
            let _ = tokio::time::timeout(Duration::from_secs(1), open.serving).await;
        }
    }

    fn file(&self) -> PathBuf {
        self.config_dir.join("device-door.json")
    }

    /// Nothing if this Ocean left nothing in Tailscale, or the file is damaged.
    fn saved(&self) -> Option<Saved> {
        serde_json::from_slice(&std::fs::read(self.file()).ok()?).ok()
    }

    fn save(&self, open: Option<&Computer>) -> Result<(), ApiError> {
        let contents = json!({ "open": open });
        write_private(&self.file(), contents.to_string().as_bytes()).map_err(|error| {
            tracing::warn!(%error, "access for connected devices was not saved");
            ApiError::internal("access_not_saved")
                .saying("Ocean could not save this. Look at Ocean's log, then try again.")
        })
    }

    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(|poison| poison.into_inner())
    }
}

/// What a request is compared with.
#[derive(Clone)]
struct Checks {
    host: String,
    /// The owner. Nobody, if this computer is signed in by tag.
    sign_in: Option<String>,
    devices: Arc<Devices>,
    web: Arc<Web>,
    closed: CancellationToken,
}

/// The person who asks, as Tailscale says.
#[derive(Clone)]
struct SignIn(String);

/// The daemon's `routes` behind the second check, beside the door's own.
fn router(routes: Router<AppState>, checks: Checks) -> Router<AppState> {
    let people = Router::new()
        .route("/v1/devices/knock", post(knock))
        .route("/v1/devices/self", get(standing).delete(leave))
        .route("/api/config", get(config))
        .merge(routes.layer(from_fn_with_state(checks.clone(), connected)))
        .layer(from_fn_with_state(checks.clone(), from_own_page))
        .layer(from_fn_with_state(checks.clone(), pages))
        .layer(from_fn_with_state(checks.clone(), from_this_person));
    let machines = machine::routes()
        .layer(from_fn(machine::from_no_page))
        .layer(from_fn_with_state(checks, from_the_network));
    // The page for an unknown address is the last one's, so that comes after the checks.
    machines.merge(people)
}

/// The script on a machine: only the network counts here, and whoever is not the
/// owner is refused once Tailscale has said who it is.
async fn from_the_network(
    State(checks): State<Checks>,
    mut request: Request,
    next: Next,
) -> Result<Response, Said> {
    over_the_private_network(&checks, request.headers())?;
    let Checks { host, sign_in, .. } = checks;
    request.extensions_mut().insert(AtTheDoor { host, sign_in });
    Ok(next.run(request).await)
}

fn over_the_private_network(checks: &Checks, headers: &HeaderMap) -> Result<(), ApiError> {
    if text(headers, "host") != Some(checks.host.as_str()) {
        return Err(ApiError::forbidden("wrong_address")
            .saying("Use the address that Ocean shows on the computer."));
    }
    if headers.contains_key("tailscale-funnel-request") {
        return Err(ApiError::forbidden("not_private")
            .saying("Ocean answers only on your private Tailscale network."));
    }
    Ok(())
}

/// First check: the request came over the private network from the owner's
/// sign-in. Tailscale writes these headers and drops those that a device sends.
async fn from_this_person(
    State(checks): State<Checks>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let headers = request.headers();
    over_the_private_network(&checks, headers)?;
    let Some(sign_in) = text(headers, "tailscale-user-login").filter(|name| !name.is_empty())
    else {
        return Err(ApiError::forbidden("no_sign_in").saying(
            "Open this on the other device, signed in to Tailscale as you. The computer that \
             Ocean runs on does not say who asks.",
        ));
    };
    if checks.sign_in.as_deref().is_some_and(|own| own != sign_in) {
        return Err(ApiError::forbidden("other_sign_in").saying(
            "This device is signed in to Tailscale as someone else. Use the same account as on \
             the computer that Ocean runs on.",
        ));
    }
    let sign_in = SignIn(sign_in.to_string());
    request.extensions_mut().insert(sign_in);
    Ok(next.run(request).await)
}

/// The web app is the same for everybody, and a link in another app may lead to
/// it. What the daemon has a route for is data and is checked further, except
/// for the text at its start.
async fn pages(State(checks): State<Checks>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let is_route = request.extensions().get::<MatchedPath>().is_some() && path != "/";
    let is_data = is_route || path.starts_with("/v1/") || path.starts_with("/api/");
    if request.method() != Method::GET || is_data {
        return next.run(request).await;
    }
    checks.web.answer(path, request.headers())
}

/// No page of another site asks in the device's name. Other computers of the
/// network have pages on the same site, so that is not enough either.
async fn from_own_page(
    State(checks): State<Checks>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let headers = request.headers();
    let origin = headers.get(header::ORIGIN);
    let own = origin.map_or(request.method() == Method::GET, |origin| {
        origin.as_bytes().strip_prefix(b"https://") == Some(checks.host.as_bytes())
    });
    let site = headers.get("sec-fetch-site");
    if !own || site.is_some_and(|site| site != "same-origin" && site != "none") {
        return Err(not_allowed());
    }
    Ok(next.run(request).await)
}

/// Second check: a connected device asks for something that it may do.
async fn connected(
    State(checks): State<Checks>,
    Extension(sign_in): Extension<SignIn>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let caller = caller(&checks.devices, request.headers(), &sign_in)?;
    let path = request.extensions().get::<MatchedPath>();
    let asked = path.map(|path| (request.method().as_str(), path.as_str()));
    let named = |rules: &[&str]| rules.iter().any(|rule| rule.split_once(' ') == asked);
    if !caller.send && named(SEND) {
        return Err(ApiError::forbidden("device_may_not_send")
            .saying("This device can read and approve. Let it send on the computer first."));
    }
    if !named(RULES) && !named(SEND) {
        return Err(not_allowed());
    }
    let headers = request.headers_mut();
    let private: Vec<HeaderName> = headers
        .keys()
        .filter(|name| is_private(name))
        .cloned()
        .collect();
    for name in private {
        headers.remove(name);
    }
    request.extensions_mut().insert(caller.clone());
    let mut over = Box::pin(async move {
        tokio::select! {
            () = checks.closed.cancelled() => door_closed(),
            () = checks.devices.gone(&caller) => not_connected(),
        }
    });
    // A request can still be on its way in then.
    let mut response = tokio::select! {
        biased;
        response = next.run(request) => response,
        why = &mut over => return Err(why),
    };
    // Without its length an answer that is cut would look like a whole one.
    if let Some(length) = response.body().size_hint().exact() {
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_LENGTH, length.into());
    }
    let over = async {
        over.await;
    };
    Ok(response.map(|body| Body::from_stream(stream_until(body.into_data_stream(), over))))
}

/// On the owner's port these say who asks, or stand for the owner.
fn is_private(name: &HeaderName) -> bool {
    let name = name.as_str();
    ["cookie", "authorization", OPERATOR_HEADER].contains(&name)
        || name.starts_with("tailscale-")
        || name.starts_with("x-forwarded-")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Code {
    code: String,
}

/// Send a code in. The answer is the number to show; the cookie is of use only
/// after the owner's yes.
async fn knock(
    State(state): State<AppState>,
    Extension(SignIn(sign_in)): Extension<SignIn>,
    headers: HeaderMap,
    body: super::routes::Body<Code>,
) -> Result<impl IntoResponse, ApiError> {
    let Code { code } = fields(body)?;
    let address = caller_address(&headers)?;
    let agent = text(&headers, "user-agent").unwrap_or_default();
    let label = ["iPhone", "iPad", "Android", "Mac", "Windows", "Linux"]
        .into_iter()
        .find(|name| agent.contains(name));
    let label = label.unwrap_or_default();
    let knock = state.devices.knock(&code, &sign_in, address, label)?;
    Ok((
        [(
            header::SET_COOKIE,
            cookie(&knock.secret, LIFE.num_seconds()),
        )],
        Json(json!({ "ok": true, "number": knock.number })),
    ))
}

#[derive(Deserialize)]
struct Asked {
    /// From a new link, for a device that is in already.
    code: Option<String>,
}

/// Tell a device how it stands, before and after it is connected.
async fn standing(
    State(state): State<AppState>,
    Extension(SignIn(sign_in)): Extension<SignIn>,
    Query(Asked { code }): Query<Asked>,
    headers: HeaderMap,
) -> Json<Value> {
    let secret = secret(&headers).unwrap_or_default();
    Json(match state.devices.standing(secret, &sign_in) {
        Standing::Waiting => json!({ "ok": true, "state": "waiting" }),
        Standing::Refused => json!({ "ok": true, "state": "refused" }),
        Standing::Unknown => json!({ "ok": true, "state": "unknown" }),
        Standing::Connected { name, send, open } => json!({
            "ok": true,
            "state": "connected",
            "name": name,
            "send": send,
            "open": open.or_else(|| state.devices.opens(&code?)),
        }),
    })
}

/// What the web app asks first. An empty `daemon_url` means the door itself.
async fn config(
    State(state): State<AppState>,
    Extension(sign_in): Extension<SignIn>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let caller = caller(&state.devices, &headers, &sign_in)?;
    Ok(Json(json!({
        "daemon_url": "",
        "has_auth": true,
        "device": { "name": caller.name, "send": caller.send },
        "computer": text(&headers, "host").map(short),
    })))
}

/// A device removes itself.
async fn leave(
    State(state): State<AppState>,
    Extension(sign_in): Extension<SignIn>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let caller = caller(&state.devices, &headers, &sign_in)?;
    state.devices.remove(&caller.id)?;
    Ok((
        [(header::SET_COOKIE, cookie("", 0))],
        Json(json!({ "ok": true })),
    ))
}

fn caller(
    devices: &Devices,
    headers: &HeaderMap,
    SignIn(sign_in): &SignIn,
) -> Result<DeviceCaller, ApiError> {
    secret(headers)
        .and_then(|secret| devices.check(secret, sign_in).ok())
        .ok_or_else(not_connected)
}

fn not_connected() -> ApiError {
    ApiError::unauthorized("device_not_connected")
        .saying("This device is not connected to Ocean. Connect it with a new code.")
}

fn door_closed() -> ApiError {
    ApiError::service_unavailable("door_closed").saying(
        "Ocean is restarting, or no longer lets devices in. If you sent something, look whether \
         it arrived before you send it again.",
    )
}

fn secret(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|cookies| cookies.to_str().ok())
        .flat_map(|cookies| cookies.split(';'))
        .find_map(|cookie| cookie.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

fn cookie(secret: &str, seconds: i64) -> String {
    format!("{COOKIE}={secret}; Path=/; Max-Age={seconds}; Secure; HttpOnly; SameSite=Strict")
}

/// What the owner calls the computer: `studio` of `studio.example.ts.net`.
fn short(address: &str) -> &str {
    address.split('.').next().unwrap_or(address)
}

/// Where a request came from, as Tailscale says.
pub(super) fn caller_address(headers: &HeaderMap) -> Result<IpAddr, ApiError> {
    let address = text(headers, "x-forwarded-for").and_then(|address| address.parse().ok());
    address.ok_or(ApiError::bad_request("invalid_request"))
}

fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

fn not_allowed() -> ApiError {
    ApiError::forbidden("not_allowed_from_device")
        .saying("A connected device cannot do this. Do it on the computer that Ocean runs on.")
}
