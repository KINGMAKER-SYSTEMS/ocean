mod sending;

use std::sync::atomic::{AtomicU16, Ordering};

use async_trait::async_trait;
use axum::{
    http::{HeaderValue, StatusCode},
    middleware::from_fn,
};
use http_body_util::BodyExt as _;
use tempfile::TempDir;
use tokio::{task::yield_now, time::timeout};
use tower::ServiceExt as _;
use uuid::Uuid;

use super::*;
use crate::{
    bus::EventBus,
    devices::{
        sha256,
        tests::{daemon, join, knock, send, ANA, OWNER},
        web::tests::write_app,
        LOOK_AGAIN,
    },
};

pub(in crate::devices) const ADDRESS: &str = "studio.example.ts.net";
const BOB: &str = "bob@example.com";
/// Long enough for a busy machine, and shorter than `LOOK_AGAIN`.
const SOON: Duration = Duration::from_secs(5);
/// What `tailscale` is told when access is turned on, with `P` for the port.
const ON: [&str; 4] = [
    "status --json",
    "serve status --json",
    "serve --bg --yes --https=P http://127.0.0.1:P",
    "serve status --json",
];
const OFF: [&str; 2] = ["serve status --json", "serve --https=P off"];

/// A `tailscale` that changes nothing but its own settings.
#[derive(Default)]
pub(in crate::devices) struct Fake {
    status: Mutex<Value>,
    serve: Mutex<Value>,
    /// What it says about whoever asks.
    pub(in crate::devices) whois: Mutex<Value>,
    /// Calls that start like this change nothing and end like that.
    broken: Mutex<Option<(&'static str, Result<(), Problem>)>>,
    calls: Mutex<Vec<String>>,
}

#[async_trait]
impl Tailnet for Fake {
    async fn run(&self, arguments: &[&str]) -> Result<Vec<u8>, Problem> {
        // A real program does not answer at once either.
        yield_now().await;
        let call = arguments.join(" ");
        self.calls.lock().unwrap().push(call.clone());
        match *self.broken.lock().unwrap() {
            Some((start, end)) if call.starts_with(start) => return end.map(|()| Vec::new()),
            _ => {}
        }
        let mut serve = self.serve.lock().unwrap();
        let port = |option: &str| option.strip_prefix("--https=").unwrap().to_string();
        let printed = match arguments {
            ["status", "--json"] => self.status.lock().unwrap().to_string(),
            ["whois", "--json", _] => self.whois.lock().unwrap().to_string(),
            ["serve", "status", "--json"] => serve.to_string(),
            ["serve", "--bg", "--yes", https, target] => {
                let port = port(https);
                serve["TCP"][&port] = json!({ "HTTPS": true });
                serve["Web"][format!("{ADDRESS}:{port}")] =
                    json!({ "Handlers": { "/": { "Proxy": target } } });
                "Serve started and running in the background.".to_string()
            }
            ["serve", https, "off"] => {
                let port = port(https);
                serve["TCP"].as_object_mut().unwrap().remove(&port);
                let sites = serve["Web"].as_object_mut().unwrap();
                sites.remove(&format!("{ADDRESS}:{port}")).unwrap();
                String::new()
            }
            other => panic!("tailscale {other:?}"),
        };
        Ok(printed.into_bytes())
    }
}

fn signed_in_as(person: &str) -> Value {
    json!({
        "BackendState": "Running",
        "Self": {
            "DNSName": format!("{ADDRESS}."),
            "UserID": 4711,
            "TailscaleIPs": ["192.0.2.10", "2001:db8::10"],
        },
        "User": { "4711": { "LoginName": person } },
        "CertDomains": [ADDRESS],
    })
}

/// For the many tests that never open it.
impl Default for Door {
    fn default() -> Self {
        Self::new(Path::new("/nowhere"), Arc::new(Fake::default()))
    }
}

/// A free port that no other test gets, also while its door is closed: the ports
/// that the system hands out by itself are higher. This binds nothing, because a
/// closed socket can live on for a moment; see [`Door::listen`].
fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let first = std::process::id() as u16 % 100 * 100;
    loop {
        let port = 20_000 + (first + NEXT.fetch_add(1, Ordering::Relaxed)) % 10_000;
        if std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err() {
            return port;
        }
    }
}

/// Another program that has the port.
async fn take(port: u16) -> TcpListener {
    let address = (Ipv4Addr::LOCALHOST, port);
    let taken = async {
        loop {
            match TcpListener::bind(address).await {
                Ok(listener) => return listener,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    };
    timeout(SOON, taken).await.expect("the port gets free")
}

/// An Ocean whose door uses a free port and the fake `tailscale`.
pub(in crate::devices) struct Ocean {
    pub(in crate::devices) state: AppState,
    pub(in crate::devices) tailnet: Arc<Fake>,
    pub(in crate::devices) port: u16,
    pub(in crate::devices) folder: TempDir,
    client: reqwest::Client,
}

impl Ocean {
    pub(in crate::devices) fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let (state, _) = daemon(&folder);
        let mut ocean = Self {
            state,
            tailnet: Arc::default(),
            port: free_port(),
            folder,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
        };
        *ocean.tailnet.status.lock().unwrap() = signed_in_as(ANA);
        ocean.state.door = ocean.door();
        ocean
    }

    async fn open() -> Self {
        let ocean = Self::new();
        let (status, answer) = ocean.access(true).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        ocean
    }

    fn door(&self) -> Arc<Door> {
        Arc::new(Door {
            port: self.port,
            web_dir: Some(self.web_dir()),
            ..Door::new(self.folder.path(), self.tailnet.clone())
        })
    }

    /// Without [`write_app`] there is nothing in it.
    fn web_dir(&self) -> PathBuf {
        self.folder.path().join("dist")
    }

    /// Stop and start again with the same folders.
    async fn restart(&mut self) {
        self.state.shutdown.cancel();
        self.state.door.close().await;
        self.state.shutdown = CancellationToken::new();
        self.state.door = self.door();
        self.state.door.reopen(&self.state).await;
    }

    pub(in crate::devices) async fn owner(&self, route: &str, body: Value) -> (StatusCode, Value) {
        let app = crate::app_router(Default::default(), Default::default(), true);
        send(&app.with_state(self.state.clone()), &[OWNER], route, body).await
    }

    pub(in crate::devices) async fn access(&self, on: bool) -> (StatusCode, Value) {
        self.owner("POST /v1/devices/access", json!({ "on": on }))
            .await
    }

    /// What the owner sees without asking for a change.
    async fn shown(&self) -> Value {
        self.owner("GET /v1/devices", json!({})).await.1["access"].clone()
    }

    /// A file cannot be written where a folder is.
    fn make_unwritable(&self) {
        std::fs::create_dir(self.folder.path().join("device-door.tmp")).unwrap();
    }

    /// Whether somebody answers. The copy of a closed socket that a starting program
    /// has takes connections as well. On macOS the program can even keep it.
    async fn is_open(&self) -> bool {
        let url = format!("http://127.0.0.1:{}/", self.port);
        let answer = self.client.get(url).timeout(SOON).send().await;
        answer.is_ok()
    }

    /// What `tailscale` was told since the last time, with `P` for the port.
    fn calls(&self) -> Vec<String> {
        let port = self.port.to_string();
        let calls = std::mem::take(&mut *self.tailnet.calls.lock().unwrap());
        calls.iter().map(|call| call.replace(&port, "P")).collect()
    }

    fn host(&self) -> String {
        format!("{ADDRESS}:{}", self.port)
    }

    /// What Tailscale and a browser on Ocean's own page send along.
    pub(in crate::devices) fn headers(&self, secret: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("host", self.host()),
            ("origin", format!("https://{}", self.host())),
            ("sec-fetch-site", "same-origin".into()),
            ("tailscale-user-login", ANA.into()),
            ("x-forwarded-for", "203.0.113.7".into()),
            ("user-agent", "Mozilla/5.0 (iPhone; like Mac OS X)".into()),
            ("cookie", format!("theme=dark; {COOKIE}={secret}")),
        ] {
            headers.insert(name, value.parse().unwrap());
        }
        headers
    }

    /// What the door serves, with `routes` behind it and no listener.
    fn app(&self, routes: Router<AppState>) -> Router {
        let checks = Checks {
            host: self.host(),
            sign_in: Some(ANA.into()),
            devices: self.state.devices.clone(),
            web: Arc::new(Web::load(Some(&self.web_dir()), "studio")),
            closed: CancellationToken::new(),
        };
        router(routes, checks).with_state(self.state.clone())
    }

    pub(in crate::devices) async fn send(
        &self,
        route: &str,
        headers: HeaderMap,
        body: Value,
    ) -> reqwest::Response {
        let (method, path) = route.split_once(' ').unwrap();
        let url = format!("http://127.0.0.1:{}{path}", self.port);
        let request = self.client.request(method.parse().unwrap(), url);
        let request = request.json(&body).headers(headers);
        request.send().await.unwrap()
    }

    pub(in crate::devices) async fn ask(
        &self,
        route: &str,
        headers: HeaderMap,
    ) -> (StatusCode, Value) {
        let answer = self.send(route, headers, json!({})).await;
        let status = answer.status();
        let body = answer.bytes().await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    async fn knock(&self, code: &str, headers: HeaderMap) -> (StatusCode, Value, String) {
        let body = json!({ "code": code });
        let answer = self.send("POST /v1/devices/knock", headers, body).await;
        let cookie = answer.headers().get("set-cookie");
        let cookie = cookie.map(|cookie| cookie.to_str().unwrap().to_string());
        let status = answer.status();
        (
            status,
            answer.json().await.unwrap(),
            cookie.unwrap_or_default(),
        )
    }
}

async fn through(app: &Router, route: &str, headers: HeaderMap) -> Response {
    let (method, path) = route.split_once(' ').unwrap();
    let request = axum::http::Request::builder().method(method).uri(path);
    let mut request = request.body(Body::empty()).unwrap();
    *request.headers_mut() = headers;
    app.clone().oneshot(request).await.unwrap()
}

async fn json_of(answer: Response) -> (StatusCode, Value) {
    let status = answer.status();
    let body = answer.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or_default())
}

/// Whether the answer ends within `limit`, whatever it says before.
async fn ends(answer: &mut reqwest::Response, limit: Duration) -> bool {
    let end = async { while answer.chunk().await.unwrap().is_some() {} };
    timeout(limit, end).await.is_ok()
}

fn refused(answer: (StatusCode, Value), status: StatusCode, code: &str, about: &str) {
    assert_eq!(
        (answer.0, answer.1["error"].as_str()),
        (status, Some(code)),
        "{about}"
    );
    let message = answer.1["message"].as_str().unwrap_or_default();
    assert!(message.ends_with('.'), "{about}: {message}");
}

// ── Opening and closing ──────────────────────────────────────────────────

#[tokio::test]
async fn the_owner_opens_the_door_and_closes_it() {
    let ocean = Ocean::new();
    let other = json!({
        "TCP": { "443": { "HTTPS": true } },
        "Web": { format!("{ADDRESS}:443"): {
            "Handlers": { "/": { "Proxy": "http://127.0.0.1:3000" } },
        } },
    });
    *ocean.tailnet.serve.lock().unwrap() = other.clone();
    let closed = json!({
        "on": false, "address": null, "sign_in": null, "web_app": null, "problem": null,
    });
    assert_eq!(ocean.shown().await, closed);
    // It was never open: there is nothing to do and nothing to ask.
    let (status, answer) = ocean.access(false).await;
    assert_eq!((status, &answer["on"]), (StatusCode::OK, &json!(false)));
    assert!(!ocean.is_open().await && ocean.calls().is_empty());

    let (status, mut answer) = ocean.access(true).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let open = json!({
        "on": true, "address": ADDRESS, "sign_in": ANA, "web_app": false, "problem": null,
    });
    assert_eq!(ocean.shown().await, open);
    assert_eq!(
        answer.as_object_mut().unwrap().remove("ok"),
        Some(true.into())
    );
    assert_eq!(answer, open);
    assert_eq!(ocean.calls(), ON);
    let (_, secret) = join(&ocean.state.devices, "iPhone", false);
    let (status, _) = ocean.ask("GET /health", ocean.headers(&secret)).await;
    assert_eq!(status, StatusCode::OK);

    // Turning it on again repairs the way to it and cuts nobody off.
    let headers = ocean.headers(&secret);
    let mut stream = ocean.send("GET /v1/events", headers, json!({})).await;
    *ocean.tailnet.serve.lock().unwrap() = other.clone();
    assert_eq!(ocean.access(true).await.0, StatusCode::OK);
    assert_ne!(*ocean.tailnet.serve.lock().unwrap(), other);
    assert!(!ends(&mut stream, Duration::from_millis(300)).await);
    assert_eq!(ocean.calls(), ON);

    let (status, answer) = ocean.access(false).await;
    assert_eq!((status, &answer["on"]), (StatusCode::OK, &json!(false)));
    assert_eq!(ocean.shown().await, closed);
    assert!(ends(&mut stream, SOON).await && !ocean.is_open().await);
    assert_eq!(*ocean.tailnet.serve.lock().unwrap(), other);
    assert_eq!(ocean.calls(), OFF);
    // What leads to the port from now on can be another Ocean's.
    assert_eq!(ocean.access(false).await.0, StatusCode::OK);
    assert!(ocean.calls().is_empty());
    // The device itself is still connected, for the next time.
    assert!(ocean.state.devices.check(&secret, ANA).is_ok());
}

#[tokio::test]
async fn the_owner_sees_the_name_before_anything_changes() {
    let ocean = Ocean::new();
    let look = || ocean.owner("GET /v1/devices/access", json!({}));
    let mut seen = json!({ "ok": true, "on": false, "address": ADDRESS, "sign_in": ANA });
    assert_eq!(look().await, (StatusCode::OK, seen.clone()));
    assert!(!ocean.is_open().await);
    assert_eq!(ocean.calls(), ["status --json"]);

    assert_eq!(ocean.access(true).await.0, StatusCode::OK);
    seen["on"] = true.into();
    assert_eq!(look().await.1, seen);
    // A yes to the old name is none to the new one.
    let mut renamed = signed_in_as(ANA);
    renamed["Self"]["DNSName"] = json!("attic.example.ts.net.");
    renamed["CertDomains"] = json!(["attic.example.ts.net"]);
    *ocean.tailnet.status.lock().unwrap() = renamed;
    seen["on"] = false.into();
    seen["address"] = "attic.example.ts.net".into();
    assert_eq!(look().await.1, seen);

    *ocean.tailnet.broken.lock().unwrap() = Some(("status", Err(Problem::TailscaleMissing)));
    let status = StatusCode::CONFLICT;
    refused(look().await, status, "tailscale_missing", "no program");
}

#[tokio::test]
async fn whatever_stands_in_the_way_changes_nothing() {
    let status = |field: &str, value: Value| {
        let mut status = signed_in_as(ANA);
        status[field] = value;
        status
    };
    let good = signed_in_as(ANA);
    let site = |handlers: Value| {
        json!({
            "TCP": { "PORT": { "HTTPS": true } },
            "Web": { format!("{ADDRESS}:PORT"): { "Handlers": handlers } },
        })
    };
    let free = Value::Null;
    let missing = Some(("status", Err(Problem::TailscaleMissing)));
    let off = Some(("status", Err(Problem::TailscaleFailed)));
    let denied = Some(("serve --bg", Err(Problem::NeedsPermission)));
    let failed = Some(("serve --bg", Err(Problem::TailscaleFailed)));
    // It ends well, but asks to visit a web page first.
    let asking = Some(("serve --bg", Ok(())));
    for (code, broken, status, serve) in [
        ("tailscale_missing", missing, &good, &free),
        ("signed_out", off, &good, &free),
        (
            "signed_out",
            None,
            &status("BackendState", json!("NeedsLogin")),
            &free,
        ),
        (
            "https_off",
            None,
            &status("CertDomains", Value::Null),
            &free,
        ),
        // Whose sign-in counts is not clear, so nobody's does.
        ("tailscale_failed", None, &status("User", json!({})), &free),
        ("needs_permission", denied, &good, &free),
        ("tailscale_failed", failed, &good, &free),
        ("tailscale_failed", asking, &good, &free),
        (
            "port_in_use",
            None,
            &good,
            &json!({ "TCP": { "PORT": { "TCPForward": "127.0.0.1:22" } } }),
        ),
        (
            "port_in_use",
            None,
            &good,
            &json!({ "Foreground": { "a1": { "TCP": { "PORT": { "HTTPS": true } } } } }),
        ),
        (
            "port_in_use",
            None,
            &good,
            &site(json!({ "/": { "Proxy": "http://127.0.0.1:3000" } })),
        ),
        (
            "port_in_use",
            None,
            &good,
            &site(json!({ "/photos": { "Path": "/srv/photos" } })),
        ),
    ] {
        let ocean = Ocean::new();
        let serve = serve.to_string().replace("PORT", &ocean.port.to_string());
        let before: Value = serde_json::from_str(&serve).unwrap();
        *ocean.tailnet.serve.lock().unwrap() = before.clone();
        *ocean.tailnet.status.lock().unwrap() = status.clone();
        *ocean.tailnet.broken.lock().unwrap() = broken;
        let about = format!("{broken:?} {status} {serve}");
        refused(ocean.access(true).await, StatusCode::CONFLICT, code, &about);
        assert!(!ocean.is_open().await, "{about}");
        assert_eq!(*ocean.tailnet.serve.lock().unwrap(), before);
        assert_eq!(ocean.shown().await["on"], false, "{about}");
        let saved = ocean.state.door.saved().and_then(|saved| saved.open);
        assert!(saved.is_none(), "{about}");
    }

    let ocean = Ocean::new();
    let _taken = take(ocean.port).await;
    let answer = ocean.access(true).await;
    refused(answer, StatusCode::CONFLICT, "port_in_use", "a program");
    assert!(ocean.tailnet.serve.lock().unwrap().is_null());
    assert!(ocean.state.door.saved().is_none());

    let ocean = Ocean::new();
    ocean.make_unwritable();
    let answer = ocean.access(true).await;
    let status = StatusCode::INTERNAL_SERVER_ERROR;
    refused(answer, status, "access_not_saved", "the file");
    assert!(ocean.tailnet.serve.lock().unwrap().is_null());
    assert!(!ocean.is_open().await);
}

#[tokio::test]
async fn one_change_follows_another_and_none_stops_halfway() {
    let ocean = Ocean::new();
    // The one who asks can hang up before Tailscale has answered.
    let asked = timeout(Duration::ZERO, ocean.access(true)).await;
    assert!(asked.is_err());
    let open = async {
        while ocean.shown().await["on"] == false {
            yield_now().await;
        }
    };
    timeout(SOON, open).await.unwrap();
    assert_eq!(ocean.calls(), ON);

    let (off, on) = tokio::join!(ocean.access(false), ocean.access(true));
    assert_eq!((off.0, on.0), (StatusCode::OK, StatusCode::OK));
    assert_eq!(ocean.calls(), [&OFF[..], &ON[..]].concat());
    assert!(ocean.is_open().await);
}

#[tokio::test]
async fn it_closes_even_if_nothing_else_works() {
    let ocean = Ocean::open().await;
    ocean.make_unwritable();
    let answer = ocean.access(false).await;
    let status = StatusCode::INTERNAL_SERVER_ERROR;
    refused(answer, status, "access_not_saved", "the file");
    assert!(!ocean.is_open().await);

    let mut ocean = Ocean::open().await;
    *ocean.tailnet.broken.lock().unwrap() = Some(("serve", Err(Problem::TailscaleFailed)));
    let (status, answer) = ocean.access(false).await;
    assert_eq!((status, &answer["on"]), (StatusCode::OK, &json!(false)));
    assert_eq!(answer["problem"]["error"], "tailscale_failed");
    assert_eq!(ocean.shown().await["problem"], answer["problem"]);
    assert!(!ocean.is_open().await);

    // The way to the door is taken away the next time, also after a restart.
    ocean.restart().await;
    assert!(!ocean.is_open().await);
    *ocean.tailnet.broken.lock().unwrap() = None;
    let (_, answer) = ocean.access(false).await;
    assert_eq!(answer["problem"], Value::Null);
    let nothing = json!({ "TCP": {}, "Web": {} });
    assert_eq!(*ocean.tailnet.serve.lock().unwrap(), nothing);

    // So is one that Tailscale opened before it failed.
    let ocean = Ocean::new();
    *ocean.tailnet.broken.lock().unwrap() = Some(("serve --bg", Err(Problem::TailscaleFailed)));
    assert_eq!(ocean.access(true).await.0, StatusCode::CONFLICT);
    *ocean.tailnet.broken.lock().unwrap() = None;
    ocean.tailnet.lead_here(ocean.port).await.unwrap();
    assert_eq!(ocean.access(false).await.0, StatusCode::OK);
    assert_eq!(*ocean.tailnet.serve.lock().unwrap(), nothing);

    // It must not lead to a program that took the port while Ocean was off.
    let mut ocean = Ocean::open().await;
    ocean.state.door.close().await;
    let _taken = take(ocean.port).await;
    ocean.restart().await;
    assert_eq!(ocean.shown().await["problem"]["error"], "port_in_use");
    let (_, answer) = ocean.access(false).await;
    assert_eq!(answer["problem"], Value::Null);
    assert_eq!(*ocean.tailnet.serve.lock().unwrap(), nothing);

    // What is not Ocean's stays, also if it came later.
    let ocean = Ocean::open().await;
    let port = ocean.port.to_string();
    let other = json!({ "TCP": { port: { "TCPForward": "127.0.0.1:22" } } });
    *ocean.tailnet.serve.lock().unwrap() = other.clone();
    let (_, answer) = ocean.access(false).await;
    assert_eq!(answer["problem"], Value::Null);
    assert_eq!(*ocean.tailnet.serve.lock().unwrap(), other);
}

#[tokio::test]
async fn only_an_open_door_opens_again_with_ocean() {
    let mut ocean = Ocean::new();
    ocean.restart().await;
    assert!(!ocean.is_open().await && ocean.calls().is_empty());

    assert_eq!(ocean.access(true).await.0, StatusCode::OK);
    let open = ocean.shown().await;
    ocean.calls();
    ocean.restart().await;
    assert_eq!(ocean.shown().await, open);
    let (status, _) = ocean.ask("GET /health", ocean.headers("")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(ocean.calls().is_empty());

    // Somebody took the port while Ocean was off.
    ocean.state.door.close().await;
    let taken = take(ocean.port).await;
    ocean.restart().await;
    let shown = ocean.shown().await;
    assert_eq!(shown["on"], false);
    assert_eq!(shown["problem"]["error"], "port_in_use");
    drop(taken);
    assert_eq!(ocean.access(true).await.0, StatusCode::OK);
    assert_eq!(ocean.shown().await, open);

    assert_eq!(ocean.access(false).await.0, StatusCode::OK);
    ocean.restart().await;
    assert!(!ocean.is_open().await);
    let file = ocean.folder.path().join("device-door.json");
    std::fs::write(file, "{\"open\": {\"address\"").unwrap();
    ocean.restart().await;
    assert!(!ocean.is_open().await);
}

#[tokio::test]
async fn the_door_waits_a_moment_for_its_port() {
    let ocean = Ocean::new();
    let taken = take(ocean.port).await;
    let freed = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(taken);
    };
    let ((status, answer), ()) = tokio::join!(ocean.access(true), freed);
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(ocean.is_open().await);
}

#[test]
fn main_opens_it_again_at_the_start() {
    let main = include_str!("../../main.rs");
    let main = main.split("\n#[cfg(test)]\nmod tests").next().unwrap();
    let call = "\n    state.door.reopen(&state).await;\n";
    assert_eq!(main.matches(call).count(), 1);
}

#[tokio::test]
async fn a_new_name_or_sign_in_of_the_computer_replaces_the_open_door() {
    let ocean = Ocean::open().await;
    let (_, secret) = join(&ocean.state.devices, "iPhone", false);
    let headers = ocean.headers(&secret);
    let mut stream = ocean.send("GET /v1/events", headers, json!({})).await;
    *ocean.tailnet.status.lock().unwrap() = signed_in_as(BOB);
    let (status, answer) = ocean.access(true).await;
    assert_eq!((status, &answer["sign_in"]), (StatusCode::OK, &json!(BOB)));
    assert!(ends(&mut stream, SOON).await);
    let answer = ocean.ask("GET /health", ocean.headers(&secret)).await;
    refused(answer, StatusCode::FORBIDDEN, "other_sign_in", "before");
}

// ── Who comes in ─────────────────────────────────────────────────────────

#[tokio::test]
async fn only_the_owner_at_the_right_address_gets_to_the_door() {
    let ocean = Ocean::open().await;
    let (_, secret) = join(&ocean.state.devices, "iPhone", true);
    let host = ocean.host();
    let refusals = [
        ("host", format!("127.0.0.1:{}", ocean.port), "wrong_address"),
        ("host", ADDRESS.to_string(), "wrong_address"),
        ("host", format!("{ADDRESS}:4780"), "wrong_address"),
        ("host", format!("evil.{host}"), "wrong_address"),
        ("host", format!("{host}.example.org"), "wrong_address"),
        ("tailscale-funnel-request", "?1".into(), "not_private"),
        ("tailscale-user-login", String::new(), "no_sign_in"),
        ("tailscale-user-login", BOB.into(), "other_sign_in"),
    ];
    for route in [
        "GET /health",
        "GET /v1/devices/self",
        "POST /v1/devices/knock",
        "GET /elsewhere",
    ] {
        for (name, value, code) in &refusals {
            let mut headers = ocean.headers(&secret);
            headers.insert(*name, value.parse().unwrap());
            let answer = ocean.ask(route, headers).await;
            refused(
                answer,
                StatusCode::FORBIDDEN,
                code,
                &format!("{route} {value}"),
            );
        }
        let mut headers = ocean.headers(&secret);
        headers.remove("tailscale-user-login");
        let answer = ocean.ask(route, headers).await;
        refused(answer, StatusCode::FORBIDDEN, "no_sign_in", route);
    }
}

#[tokio::test]
async fn a_computer_signed_in_by_tag_lets_any_person_try() {
    let ocean = Ocean::new();
    let mut status = signed_in_as("tagged-devices");
    status["Self"]["Tags"] = json!(["tag:server"]);
    *ocean.tailnet.status.lock().unwrap() = status;
    let (status, answer) = ocean.access(true).await;
    assert_eq!((status, &answer["sign_in"]), (StatusCode::OK, &Value::Null));

    let (code, _) = ocean.state.devices.make_code(None).unwrap();
    let mut headers = ocean.headers("");
    headers.remove("tailscale-user-login");
    let nobody = ocean.ask("GET /v1/devices/self", headers.clone()).await;
    refused(nobody, StatusCode::FORBIDDEN, "no_sign_in", "nobody");
    headers.insert("tailscale-user-login", HeaderValue::from_static(BOB));
    assert_eq!(ocean.knock(&code, headers).await.0, StatusCode::OK);
    let waiting = ocean.state.devices.overview().unwrap().waiting;
    assert_eq!(waiting.unwrap().sign_in, BOB);
}

#[tokio::test]
async fn only_a_connected_device_reads() {
    let ocean = Ocean::open().await;
    let (_, secret) = join(&ocean.state.devices, "iPhone", false);
    let waiting = knock(&ocean.state.devices).secret;
    let mut unknown = secret.clone();
    unknown.replace_range(..1, if secret.starts_with('A') { "B" } else { "A" });
    for (cookie, about) in [
        (String::new(), "no cookie"),
        (format!("{COOKIE}="), "empty"),
        (format!("{COOKIE}={unknown}"), "unknown"),
        (format!("{COOKIE}={}", sha256(&secret)), "what the list has"),
        (format!("{COOKIE}={waiting}"), "waiting"),
        (format!("{COOKIE}2={secret}"), "another name"),
    ] {
        for route in [
            "GET /health",
            "GET /v1/devices",
            "GET /v1/elsewhere",
            "GET /api/config",
        ] {
            let mut headers = ocean.headers("");
            headers.insert("cookie", cookie.parse().unwrap());
            let answer = ocean.ask(route, headers).await;
            let about = format!("{route} {about}");
            refused(
                answer,
                StatusCode::UNAUTHORIZED,
                "device_not_connected",
                &about,
            );
        }
    }
    for route in ["GET /health", "GET /v1/sessions", "GET /v1/projects"] {
        let (status, answer) = ocean.ask(route, ocean.headers(&secret)).await;
        assert_eq!(status, StatusCode::OK, "{route} {answer}");
    }
    // The owner's key opens nothing here.
    let mut headers = ocean.headers(&secret);
    headers.insert(OPERATOR_HEADER, HeaderValue::from_static(OWNER.1));
    let answer = ocean.ask("GET /v1/devices", headers).await;
    refused(answer, StatusCode::FORBIDDEN, "not_allowed_from_device", "");
}

#[tokio::test]
async fn no_other_page_asks_in_the_name_of_a_device() {
    let ocean = Ocean::open().await;
    let (_, secret) = join(&ocean.state.devices, "iPhone", true);
    let with = |name: &'static str, value: &str| {
        let mut headers = ocean.headers(&secret);
        headers.insert(name, value.parse().unwrap());
        headers
    };
    for route in [
        "GET /health",
        "GET /v1/devices/self",
        "POST /v1/devices/knock",
        "DELETE /v1/devices/self",
        "PATCH /v1/rooms/persistent/a/read-cursor",
    ] {
        for headers in [
            with("origin", "https://evil.example"),
            with("origin", &format!("http://{}", ocean.host())),
            with("origin", &format!("https://{ADDRESS}")),
            with("origin", "null"),
            with("sec-fetch-site", "cross-site"),
            // Another computer of the same network.
            with("sec-fetch-site", "same-site"),
        ] {
            let answer = ocean.ask(route, headers).await;
            refused(
                answer,
                StatusCode::FORBIDDEN,
                "not_allowed_from_device",
                route,
            );
        }
        let mut headers = ocean.headers(&secret);
        headers.remove("origin");
        if route.starts_with("GET") {
            assert_eq!(ocean.ask(route, headers).await.0, StatusCode::OK, "{route}");
        } else {
            let answer = ocean.ask(route, headers).await;
            refused(
                answer,
                StatusCode::FORBIDDEN,
                "not_allowed_from_device",
                route,
            );
        }
    }
    let typed = with("sec-fetch-site", "none");
    assert_eq!(ocean.ask("GET /health", typed).await.0, StatusCode::OK);
    assert!(ocean.state.devices.check(&secret, ANA).is_ok());
}

// ── The web app ──────────────────────────────────────────────────────────

#[tokio::test]
async fn whoever_passes_the_first_check_gets_the_web_app_and_no_data() {
    let mut ocean = Ocean::new();
    let health = async |ocean: &Ocean| ocean.owner("GET /health", json!({})).await.1;
    assert_eq!(health(&ocean).await["web_app"], false);
    write_app(ocean.folder.path());
    // Before the door is open, so that nobody gets a code for nothing.
    assert_eq!(health(&ocean).await["web_app"], true);
    let (_, answer) = ocean.access(true).await;
    assert_eq!(answer["web_app"], true);
    ocean.restart().await;
    assert_eq!(ocean.shown().await["web_app"], true);

    // A link in another app, on a device that never was here.
    let mut stranger = ocean.headers("");
    for name in ["cookie", "origin"] {
        stranger.remove(name);
    }
    stranger.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
    for (path, kind) in [
        ("/", "text/html"),
        ("/?session=a1", "text/html"),
        ("/connect", "text/html"),
        ("/connect.js", "text/javascript"),
        ("/sw.js", "text/javascript"),
        ("/../devices.json", "text/html"),
        ("/%2e%2e/devices.json", "text/html"),
    ] {
        let answer = ocean
            .send(&format!("GET {path}"), stranger.clone(), json!({}))
            .await;
        assert_eq!(answer.status(), StatusCode::OK, "{path}");
        let headers = answer.headers();
        let got = headers["content-type"].to_str().unwrap();
        assert!(got.starts_with(kind), "{path} {got}");
        assert!(headers.contains_key("content-security-policy"), "{path}");
        assert!(!answer.text().await.unwrap().contains("private"), "{path}");
    }
    for route in ["GET /health", "GET /api/config", "GET /v1/sessions"] {
        let answer = ocean.ask(route, stranger.clone()).await;
        let code = "not_allowed_from_device";
        refused(answer, StatusCode::FORBIDDEN, code, route);
        let answer = ocean.ask(route, ocean.headers("")).await;
        let code = "device_not_connected";
        refused(answer, StatusCode::UNAUTHORIZED, code, route);
    }
    stranger.insert("tailscale-user-login", HeaderValue::from_static(BOB));
    for route in ["GET /", "GET /connect"] {
        let answer = ocean.ask(route, stranger.clone()).await;
        refused(answer, StatusCode::FORBIDDEN, "other_sign_in", route);
    }
}

/// The preview of a link must not use its code up either.
#[tokio::test]
async fn opening_the_connect_page_leaves_the_code_alone() {
    let ocean = Ocean::open().await;
    let (code, _) = ocean.state.devices.make_code(None).unwrap();
    for route in ["GET /connect", "GET /connect.js", "GET /v1/devices/self"] {
        let status = ocean.ask(route, ocean.headers("")).await.0;
        assert_eq!(status, StatusCode::OK, "{route}");
    }
    let (status, ..) = ocean.knock(&code, ocean.headers("")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn the_web_app_learns_which_device_and_computer_it_runs_with() {
    let ocean = Ocean::open().await;
    for (name, send) in [("iPhone", true), ("Ana's phone", false)] {
        let (_, secret) = join(&ocean.state.devices, name, send);
        let answer = ocean.ask("GET /api/config", ocean.headers(&secret)).await;
        let config = json!({
            "daemon_url": "",
            "has_auth": true,
            "device": { "name": name, "send": send },
            "computer": "studio",
        });
        assert_eq!(answer, (StatusCode::OK, config));
    }
}

// ── What a device gets ───────────────────────────────────────────────────

#[tokio::test]
async fn a_device_gets_what_the_rules_name_and_nothing_else() {
    let ocean = Ocean::new();
    let (_, secret) = join(&ocean.state.devices, "iPhone", true);
    // In place of every handler, so that a hole here does nothing.
    let reached = from_fn(|_: Request, _: Next| async { StatusCode::IM_A_TEAPOT });
    let app = ocean.app(routes(true).route_layer(reached));
    let ask = async |route: &str| {
        let mut headers = ocean.headers(&secret);
        headers.insert(OPERATOR_HEADER, HeaderValue::from_static(OWNER.1));
        json_of(through(&app, &route.replace(['{', '}'], ""), headers).await).await
    };
    let routes = crate::banner_routes();
    let rules = [RULES, SEND].concat();
    for rule in &rules {
        let own = [" /api/", "/devices/self/alerts"];
        let own = own.iter().any(|part| rule.contains(part));
        assert!(routes.contains(rule) || own, "{rule}");
        assert_eq!(ask(rule).await.0, StatusCode::IM_A_TEAPOT, "{rule}");
    }
    // The web app is at `/`.
    let others = routes
        .iter()
        .filter(|route| !rules.contains(route) && **route != "GET /");
    for route in others.chain(&[
        "GET /v1/elsewhere",
        "GET /api/elsewhere",
        "POST /",
        "GET /v1/devices/self/elsewhere",
        "OPTIONS /health",
        "POST /health",
    ]) {
        let answer = ask(route).await;
        refused(
            answer,
            StatusCode::FORBIDDEN,
            "not_allowed_from_device",
            route,
        );
    }
    // An answer to this has no body.
    assert_eq!(ask("HEAD /health").await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_handler_sees_the_device_and_none_of_its_credentials() {
    let ocean = Ocean::new();
    let (device, secret) = join(&ocean.state.devices, "Ana's phone", true);
    let seen = |Extension(caller): Extension<DeviceCaller>, headers: HeaderMap| async move {
        let mut names: Vec<_> = headers.keys().map(ToString::to_string).collect();
        names.sort();
        Json(json!({ "device": [caller.id, caller.name], "headers": names }))
    };
    let app = ocean.app(Router::new().route("/health", get(seen)));
    let mut headers = ocean.headers(&secret);
    for name in [
        "authorization",
        "last-event-id",
        "tailscale-headers-info",
        "tailscale-user-name",
        "tailscale-user-profile-pic",
        OPERATOR_HEADER,
        "x-forwarded-host",
        "x-forwarded-proto",
    ] {
        headers.insert(name, HeaderValue::from_static(OWNER.1));
    }
    assert_eq!(
        json_of(through(&app, "GET /health", headers).await).await.1,
        json!({
            "device": [device.id, "Ana's phone"],
            "headers": ["host", "last-event-id", "origin", "sec-fetch-site", "user-agent"],
        })
    );
}

#[tokio::test]
async fn removing_a_device_ends_what_it_has_open() {
    let ocean = Ocean::open().await;
    let (device, secret) = join(&ocean.state.devices, "iPhone", true);
    let (_, other) = join(&ocean.state.devices, "iPad", true);
    let stream = |secret| ocean.send("GET /v1/events", ocean.headers(secret), json!({}));
    let (mut stream, mut other) = (stream(&secret).await, stream(&other).await);
    assert_eq!(
        (stream.status(), other.status()),
        (StatusCode::OK, StatusCode::OK)
    );
    let (status, _) = ocean
        .owner(&format!("DELETE /v1/devices/{}", device.id), json!({}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(ends(&mut stream, SOON).await);
    assert!(!ends(&mut other, Duration::from_millis(300)).await);
    let answer = ocean.ask("GET /health", ocean.headers(&secret)).await;
    refused(
        answer,
        StatusCode::UNAUTHORIZED,
        "device_not_connected",
        "after",
    );
}

#[tokio::test]
async fn an_answer_that_is_cut_does_not_look_whole() {
    let ocean = Ocean::new();
    let (device, secret) = join(&ocean.state.devices, "iPhone", true);
    let removed_meanwhile = |State(state): State<AppState>| async move {
        state.devices.remove(&device.id).unwrap();
        "too late"
    };
    let app = ocean.app(Router::new().route("/health", get(removed_meanwhile)));
    let listener = ocean.state.door.listen().await.unwrap();
    tokio::spawn(async { axum::serve(listener, app).await });
    let url = format!("http://127.0.0.1:{}/health", ocean.port);
    let request = ocean.client.get(url).headers(ocean.headers(&secret));
    let answer = async { request.send().await?.bytes().await }.await;
    assert!(answer.is_err(), "{answer:?}");
}

/// Time passes by itself here, whenever nothing else is left to do.
#[tokio::test(start_paused = true)]
async fn what_ends_in_the_list_ends_what_is_open() {
    let ocean = Ocean::new();
    let list = ocean.folder.path().join("devices/devices.json");
    let ended = |_: &str| {
        let text = std::fs::read_to_string(&list).unwrap();
        let mut saved: Value = serde_json::from_str(&text).unwrap();
        saved["devices"][0]["ends_at"] = json!("2026-01-01T00:00:00Z");
        std::fs::write(&list, saved.to_string()).unwrap();
    };
    let removed_elsewhere = |id: &str| {
        let other_ocean = Devices::new(ocean.folder.path(), EventBus::new(16));
        other_ocean.remove(id).unwrap();
    };
    for end in [&ended as &dyn Fn(&str), &removed_elsewhere] {
        let (device, secret) = join(&ocean.state.devices, "iPhone", true);
        let app = ocean.app(routes(false));
        let stream = through(&app, "GET /v1/events", ocean.headers(&secret)).await;
        let mut stream = stream.into_body();
        let mut over = Box::pin(async { while stream.frame().await.is_some() {} });
        assert!(timeout(LOOK_AGAIN * 9, &mut over).await.is_err());
        end(&device.id);
        assert!(timeout(LOOK_AGAIN * 2, &mut over).await.is_ok());
    }
}

// ── Joining ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_phone_joins_asks_how_it_stands_and_leaves() {
    let ocean = Ocean::open().await;
    let devices = &ocean.state.devices;
    let how = |secret: &str| ocean.ask("GET /v1/devices/self", ocean.headers(secret));
    let unknown = json!({ "ok": true, "state": "unknown" });
    assert_eq!(how("").await.1, unknown);

    let chat = Uuid::new_v4();
    let (code, _) = devices.make_code(Some(chat)).unwrap();
    let (status, answer, cookie) = ocean.knock(&code, ocean.headers("")).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let waiting = devices.overview().unwrap().waiting;
    let waiting = waiting.unwrap();
    assert_eq!(
        (waiting.label.as_str(), waiting.sign_in.as_str()),
        ("iPhone", ANA)
    );
    let secret = cookie.strip_prefix("__Host-ocean-device=").unwrap();
    let (secret, rest) = secret.split_once("; ").unwrap();
    assert_eq!(sha256(secret), waiting.secret_sha256);
    assert_eq!(
        rest,
        "Path=/; Max-Age=7776000; Secure; HttpOnly; SameSite=Strict"
    );
    assert!(!answer.to_string().contains(secret));

    assert_eq!(
        how(secret).await.1,
        json!({ "ok": true, "state": "waiting" })
    );
    let early = ocean.ask("GET /health", ocean.headers(secret)).await;
    refused(
        early,
        StatusCode::UNAUTHORIZED,
        "device_not_connected",
        "early",
    );
    let number = answer["number"].as_u64().unwrap().try_into().unwrap();
    devices
        .connect(&waiting.id, number, "Ana's phone", false)
        .unwrap();
    let mut connected = json!({
        "ok": true, "state": "connected", "name": "Ana's phone", "send": false, "open": chat,
    });
    assert_eq!(how(secret).await.1, connected);
    let (status, _) = ocean.ask("GET /health", ocean.headers(secret)).await;
    assert_eq!(status, StatusCode::OK);

    // A device that is in opens the chat of a new link and leaves its code.
    let chat = Uuid::new_v4();
    let (code, _) = devices.make_code(Some(chat)).unwrap();
    for (code, open) in [(code.as_str(), json!(chat)), ("K7QF-2MXD", Value::Null)] {
        let route = format!("GET /v1/devices/self?code={code}");
        connected["open"] = open;
        assert_eq!(ocean.ask(&route, ocean.headers(secret)).await.1, connected);
    }
    let (_, second, cookie) = ocean.knock(&code, ocean.headers("")).await;
    assert!(second["number"].is_u64(), "{second}");
    let waiting = devices.overview().unwrap().waiting;
    devices.refuse(&waiting.unwrap().id).unwrap();
    let second = cookie.split(['=', ';']).nth(1).unwrap();
    assert_eq!(
        how(second).await.1,
        json!({ "ok": true, "state": "refused" })
    );

    let route = "DELETE /v1/devices/self";
    let left = ocean.send(route, ocean.headers(secret), json!({})).await;
    assert_eq!(left.status(), StatusCode::OK);
    assert_eq!(
        left.headers()["set-cookie"],
        "__Host-ocean-device=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Strict"
    );
    assert_eq!(how(secret).await.1, unknown);
    let again = ocean.ask(route, ocean.headers(secret)).await;
    refused(
        again,
        StatusCode::UNAUTHORIZED,
        "device_not_connected",
        "again",
    );
}

#[tokio::test]
async fn wrong_codes_count_for_the_address_that_tailscale_names() {
    let ocean = Ocean::open().await;
    let (code, _) = ocean.state.devices.make_code(None).unwrap();
    let from = |address: &str| {
        let mut headers = ocean.headers("");
        headers.insert("x-forwarded-for", address.parse().unwrap());
        headers
    };
    for _ in 0..5 {
        let (status, answer, cookie) = ocean.knock("K7QF-2MXD", from("203.0.113.7")).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            (&answer["error"], cookie.as_str()),
            (&json!("wrong_code"), "")
        );
    }
    let (_, answer, _) = ocean.knock(&code, from("203.0.113.7")).await;
    assert_eq!(answer["error"], "too_many_tries");
    let (_, answer, _) = ocean.knock(&code, from("somewhere")).await;
    assert_eq!(answer["error"], "invalid_request");
    assert_eq!(ocean.knock(&code, from("fd7a::7")).await.0, StatusCode::OK);
}
