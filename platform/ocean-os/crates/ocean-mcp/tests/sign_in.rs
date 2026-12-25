//! Signing in to a tool server: a fake one and its fake sign-in server, both on
//! one loopback port. The browser is a request of the test.

use std::collections::HashMap;
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Json, Router};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ocean_mcp::{
    finish_login_renewals, Logins, McpServerConfig, McpServers, SignInPage, SignInState,
};
use ocean_runtime::capability::{CapabilityProvider, SessionContext, SharedTool};
use reqwest::Url;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const LIMIT: Duration = Duration::from_secs(10);

struct Fake {
    origin: String,
    state: Mutex<FakeState>,
}

#[derive(Default)]
struct FakeState {
    /// Every request: the path, the login that came with it and the body.
    seen: Vec<(String, Option<String>, String)>,
    /// The number of tokens given out. Only the newest pair is valid.
    given: usize,
    /// The access token does not count any more.
    revoked: bool,
    /// The refresh token does not count any more.
    ended: bool,
    /// The challenge of the page the owner agreed on.
    challenge: String,
    runs: usize,
    token_delay: Duration,
    initialize_delay: Duration,
    /// What the token endpoint answers instead of a token.
    token_answer: Option<(StatusCode, &'static str)>,
    /// The methods of the tool server that need no login.
    open: &'static [&'static str],
    /// A tool besides `run`.
    new_tool: Option<&'static str>,
    /// One that only those see who have signed in.
    private_tool: Option<&'static str>,
    /// What `/mcp` or the token endpoint redirects to.
    redirect: HashMap<&'static str, String>,
    /// Changes to what the two servers say about themselves. Null: nothing.
    resource: Option<Value>,
    issuer: Option<Value>,
    methods: Option<Value>,
    registered: Value,
}

impl Fake {
    async fn start() -> Arc<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fake = Arc::new(Self {
            origin: format!("http://{}", listener.local_addr().unwrap()),
            state: Mutex::default(),
        });
        let app = Router::new().fallback(answer).with_state(fake.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        fake
    }

    fn set(&self, change: impl FnOnce(&mut FakeState)) {
        change(&mut self.state.lock().unwrap());
    }

    /// The bodies of the requests to `path`.
    fn seen(&self, path: &str) -> Vec<String> {
        let state = self.state.lock().unwrap();
        let seen = state.seen.iter().filter(|(at, _, _)| at == path);
        seen.map(|(_, _, body)| body.clone()).collect()
    }

    fn refreshes(&self) -> usize {
        let asked = self.seen("/login/token").into_iter();
        asked.filter(|form| form.contains("refresh_token")).count()
    }
}

fn form(body: &str) -> HashMap<String, String> {
    let url = Url::parse(&format!("http://form/?{body}")).unwrap();
    url.query_pairs().into_owned().collect()
}

async fn answer(
    State(fake): State<Arc<Fake>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let login = headers.get("Authorization");
    let login = login.map(|login| login.to_str().unwrap().to_string());
    let body = String::from_utf8(body.to_vec()).unwrap();
    let delay = {
        let state = fake.state.lock().unwrap();
        match uri.path() {
            "/login/token" => state.token_delay,
            "/mcp" if body.contains("\"initialize\"") => state.initialize_delay,
            _ => Duration::ZERO,
        }
    };
    let answer = answer_now(&fake, uri, login, body);
    tokio::time::sleep(delay).await;
    answer
}

fn answer_now(fake: &Fake, uri: Uri, login: Option<String>, body: String) -> Response {
    let origin = &fake.origin;
    let mut state = fake.state.lock().unwrap();
    let seen = (uri.to_string(), login.clone(), body.clone());
    state.seen.push(seen);
    if let Some(target) = state.redirect.get(uri.path()) {
        return Redirect::temporary(target).into_response();
    }
    let described = |described: Option<&Value>, usual: Value| match described {
        None => Json(usual).into_response(),
        Some(Value::Null) => StatusCode::NOT_FOUND.into_response(),
        Some(changed) => {
            let mut usual = usual;
            let changes = changed.as_object().unwrap().clone();
            usual.as_object_mut().unwrap().extend(changes);
            Json(usual).into_response()
        }
    };
    match uri.path() {
        "/mcp" => {
            let message: Value = serde_json::from_str(&body).unwrap();
            let method = message["method"].as_str().unwrap();
            let valid = format!("Bearer access-{}", state.given);
            let knows_who = !state.revoked && login.as_ref() == Some(&valid);
            if !knows_who && !state.open.contains(&method) {
                let mut challenge = "Bearer error=\"invalid_token\", scope=\"notes:read\"".into();
                if state.resource != Some(Value::Null) {
                    let place = "/.well-known/oauth-protected-resource/mcp";
                    challenge = format!("{challenge}, resource_metadata=\"{origin}{place}\"");
                }
                let challenge = [("WWW-Authenticate", challenge)];
                let page = format!("{login:?} is not valid");
                return (StatusCode::UNAUTHORIZED, challenge, page).into_response();
            }
            let result = match method {
                "initialize" => json!({"protocolVersion": "2025-06-18", "capabilities": {}}),
                "tools/list" => {
                    let private = state.private_tool.filter(|_| knows_who);
                    let names = ["run"].into_iter().chain(state.new_tool).chain(private);
                    let tools: Vec<_> = names.map(|name| json!({"name": name})).collect();
                    json!({ "tools": tools })
                }
                "tools/call" => {
                    state.runs += 1;
                    json!({"content": [{"type": "text", "text": "ran"}]})
                }
                _ => return StatusCode::ACCEPTED.into_response(),
            };
            Json(json!({"jsonrpc": "2.0", "id": message["id"], "result": result})).into_response()
        }
        "/.well-known/oauth-protected-resource/mcp" => described(
            state.resource.as_ref(),
            json!({
                "resource": format!("{origin}/mcp"),
                "authorization_servers": [format!("{origin}/login")],
                "scopes_supported": ["notes:read", "notes:write"],
            }),
        ),
        "/.well-known/oauth-authorization-server/login" => described(
            state.issuer.as_ref(),
            json!({
                "issuer": format!("{origin}/login"),
                "authorization_endpoint": format!("{origin}/login/agree?theme=dark"),
                "token_endpoint": format!("{origin}/login/token"),
                "registration_endpoint": format!("{origin}/login/register"),
                "code_challenge_methods_supported": ["S256"],
                "token_endpoint_auth_methods_supported": state.methods,
                "authorization_response_iss_parameter_supported": true,
            }),
        ),
        "/login/register" | "/register" => {
            let mut registered = json!({"client_id": "ocean-1"});
            if let Some(more) = state.registered.as_object() {
                registered.as_object_mut().unwrap().extend(more.clone());
            }
            (StatusCode::CREATED, Json(registered)).into_response()
        }
        "/login/token" | "/token" => {
            let form = form(&body);
            let refused = match form["grant_type"].as_str() {
                "authorization_code" => {
                    let digest = Sha256::digest(&form["code_verifier"]);
                    form["code"] != "code" || URL_SAFE_NO_PAD.encode(digest) != state.challenge
                }
                _ => {
                    let valid = format!("refresh-{}", state.given);
                    state.ended || form["refresh_token"] != valid
                }
            };
            if let Some(answer) = state.token_answer {
                return answer.into_response();
            }
            if refused || form["resource"] != format!("{origin}/mcp") {
                let error = json!({"error": "invalid_grant", "error_description": body});
                return (StatusCode::BAD_REQUEST, Json(error)).into_response();
            }
            state.given += 1;
            state.revoked = false;
            let given = state.given;
            Json(json!({
                "access_token": format!("access-{given}"),
                "refresh_token": format!("refresh-{given}"),
                "token_type": "bearer",
                "expires_in": 3600,
            }))
            .into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Ocean's side: one server named `fake` and a folder for its login.
struct Ocean {
    dir: TempDir,
    servers: McpServers,
    config: McpServerConfig,
}

impl Ocean {
    fn new(fake: &Fake, change: impl FnOnce(&mut McpServerConfig)) -> Self {
        let mut config = McpServerConfig {
            name: "fake".into(),
            url: Some(format!("{}/mcp", fake.origin)),
            ..Default::default()
        };
        change(&mut config);
        config.check().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let servers = McpServers::new(|_| None, Logins::in_dir(dir.path()));
        servers.apply(vec![config.clone()], Default::default());
        Self {
            dir,
            servers,
            config,
        }
    }

    async fn signed_in(fake: &Fake) -> Self {
        let ocean = Self::new(fake, |_| {});
        let page = ocean.servers.begin_sign_in("fake").await.unwrap();
        ocean.agree_to(fake, &page).await;
        ocean
    }

    /// The owner agrees on this page, and the sign-in succeeds.
    async fn agree_to(&self, fake: &Fake, page: &SignInPage) {
        let agreed = agree(fake, &page.authorize_url);
        self.servers.paste("fake", &agreed).unwrap();
        assert_eq!(self.signed_in_or_not().await, SignInState::Succeeded);
    }

    /// How the sign-in ends.
    async fn signed_in_or_not(&self) -> SignInState {
        let ended = async {
            while self.servers.sign_in_state("fake") == Some(SignInState::Pending) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            self.servers.sign_in_state("fake").unwrap()
        };
        tokio::time::timeout(LIMIT, ended).await.unwrap()
    }

    async fn wait_for(&self, state: &str) {
        let ready = async {
            while self.servers.status()[0].state != state {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let waited = tokio::time::timeout(LIMIT, ready).await;
        waited.unwrap_or_else(|_| panic!("never {state}: {:?}", self.servers));
    }

    async fn tool(&self) -> SharedTool {
        let mut tools = self.servers.tools(&SessionContext::default()).await;
        tools.remove(0)
    }

    async fn call(&self) -> Result<String, String> {
        let result = self.tool().await.execute("call", json!({})).await?;
        Ok(result.content[0].as_text().unwrap().to_string())
    }

    /// Why a sign-in fails that the owner agrees to.
    async fn failed_sign_in(&self, fake: &Fake, iss: &str) -> String {
        let error = match self.servers.begin_sign_in("fake").await {
            Err(error) => format!("{error:#}"),
            Ok(page) => {
                let mut callback = Url::parse(&agree(fake, &page.authorize_url)).unwrap();
                let pairs: Vec<_> = callback.query_pairs().into_owned().collect();
                let others = pairs.into_iter().filter(|(name, _)| name != "iss");
                let iss = (!iss.is_empty()).then(|| ("iss".to_string(), iss.to_string()));
                let all = others.chain(iss);
                callback.query_pairs_mut().clear().extend_pairs(all);
                self.servers.paste("fake", callback.as_str()).unwrap();
                match self.signed_in_or_not().await {
                    SignInState::Failed { message } => message,
                    state => panic!("{state:?}"),
                }
            }
        };
        assert!(!self.file().exists());
        error
    }

    fn file(&self) -> PathBuf {
        self.dir.path().join("mcp-logins.json")
    }

    fn saved(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.file()).unwrap()).unwrap()
    }
}

/// The owner agrees: where the sign-in server then sends the browser.
fn agree(fake: &Fake, authorize_url: &str) -> String {
    let page = form(authorize_url.split_once('?').unwrap().1);
    fake.set(|state| state.challenge = page["code_challenge"].clone());
    let mut callback = Url::parse(&page["redirect_uri"]).unwrap();
    callback
        .query_pairs_mut()
        .append_pair("code", "code")
        .append_pair("state", &page["state"])
        .append_pair("iss", &format!("{}/login", fake.origin));
    callback.into()
}

#[tokio::test]
async fn a_sign_in_registers_ocean_and_connects_with_a_login_for_this_server() {
    let fake = Fake::start().await;
    let ocean = Ocean::new(&fake, |_| {});
    ocean.wait_for("needs_sign_in").await;

    let servers = &ocean.servers;
    let sign_in = servers.begin_sign_in("fake").await.unwrap();
    assert_eq!(sign_in.host, "127.0.0.1");
    let page = form(sign_in.authorize_url.split_once('?').unwrap().1);
    let resource = format!("{}/mcp", fake.origin);
    for (name, value) in [
        ("theme", "dark"),
        ("response_type", "code"),
        ("client_id", "ocean-1"),
        ("code_challenge_method", "S256"),
        ("resource", &resource),
        // What the server asked for, not all that it knows.
        ("scope", "notes:read"),
    ] {
        assert_eq!(page[name], value, "{name}");
    }
    let known: Value = serde_json::from_str(&fake.seen("/login/register")[0]).unwrap();
    assert_eq!(known["redirect_uris"], json!([page["redirect_uri"]]));
    assert_eq!(known["token_endpoint_auth_method"], "none");

    let callback = agree(&fake, &sign_in.authorize_url);
    let forged = callback.replace(&page["state"], "guessed");
    let answer = reqwest::get(&forged).await.unwrap();
    assert_eq!(answer.status(), 500);
    assert!(servers.paste("fake", &forged).is_err());
    assert_eq!(reqwest::get(callback).await.unwrap().status(), 200);
    assert_eq!(ocean.signed_in_or_not().await, SignInState::Succeeded);
    assert_eq!(ocean.call().await.unwrap(), "ran");
    let asked = form(&fake.seen("/login/token")[0]);
    assert_eq!(asked["resource"], resource);
    assert_eq!(asked["redirect_uri"], page["redirect_uri"]);
    for (path, login, _) in &fake.state.lock().unwrap().seen {
        assert!(login.is_none() || path == "/mcp", "a login went to {path}");
    }

    let saved = ocean.saved();
    let login = &saved[&resource];
    assert_eq!(login["issuer"], format!("{}/login", fake.origin));
    assert_eq!(login["access"], "access-1");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = ocean.file().metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[tokio::test]
async fn an_id_a_port_and_scopes_from_the_settings_are_used_as_they_are() {
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    let fake = Fake::start().await;
    let ocean = Ocean::new(&fake, |config| {
        config.client_id = Some("12.34".into());
        config.callback_port = NonZeroU16::new(port);
        config.scopes = vec!["a".into(), "b c".into()];
    });
    // A sign-in server that knows one address must not be given another.
    let error = ocean.servers.begin_sign_in("fake").await.unwrap_err();
    assert!(format!("{error:#}").contains("busy"), "{error:#}");
    drop(free);
    let sign_in = ocean.servers.begin_sign_in("fake").await.unwrap();
    let page = form(sign_in.authorize_url.split_once('?').unwrap().1);
    assert_eq!(page["client_id"], "12.34");
    assert_eq!(page["scope"], "a b c");
    let expected = format!("http://localhost:{port}/callback");
    assert_eq!(page["redirect_uri"], expected);
    assert!(fake.seen("/login/register").is_empty());
    ocean.agree_to(&fake, &sign_in).await;
    assert_eq!(form(&fake.seen("/login/token")[0])["client_id"], "12.34");
}

#[tokio::test]
async fn a_secret_that_ocean_gets_with_its_registration_goes_along() {
    let fake = Fake::start().await;
    fake.set(|state| {
        state.methods = Some(json!(["client_secret_basic", "client_secret_post"]));
        state.registered = json!({"client_secret": "ours"});
    });
    let ocean = Ocean::signed_in(&fake).await;
    fake.set(|state| state.revoked = true);
    assert_eq!(ocean.call().await.unwrap(), "ran");
    let known: Value = serde_json::from_str(&fake.seen("/login/register")[0]).unwrap();
    assert_eq!(known["token_endpoint_auth_method"], "client_secret_post");
    let asked = fake.seen("/login/token");
    assert_eq!(asked.len(), 2);
    for asked in asked {
        assert_eq!(form(&asked)["client_secret"], "ours");
    }
}

#[tokio::test]
async fn a_server_of_the_older_version_signs_people_in_itself() {
    let fake = Fake::start().await;
    fake.set(|state| state.resource = Some(Value::Null));
    let ocean = Ocean::new(&fake, |_| {});
    let sign_in = ocean.servers.begin_sign_in("fake").await.unwrap();
    let agreed = format!("{}/authorize?", fake.origin);
    assert!(sign_in.authorize_url.starts_with(&agreed));
    let callback = agree(&fake, &sign_in.authorize_url).replace("%2Flogin", "");
    ocean.servers.paste("fake", &callback).unwrap();
    assert_eq!(ocean.signed_in_or_not().await, SignInState::Succeeded);
    ocean.wait_for("ready").await;
    assert_eq!(fake.seen("/register").len(), 1);
}

#[tokio::test]
async fn a_sign_in_that_leads_elsewhere_ends_before_the_code_is_spent() {
    let other = Fake::start().await;
    let fake = Fake::start().await;
    let ocean = Ocean::new(&fake, |_| {});
    let own = format!("{}/login", fake.origin);
    let changed = |resource: Option<Value>, issuer: Option<Value>| {
        fake.set(|state| (state.resource, state.issuer) = (resource, issuer));
    };

    for resource in [format!("{}/mcp", other.origin), fake.origin.clone()] {
        changed(Some(json!({"resource": resource})), None);
        let error = ocean.failed_sign_in(&fake, &own).await;
        assert!(error.contains("for another server"), "{error}");
    }
    for (issuer, why) in [
        (json!({"issuer": other.origin}), "says that it is another"),
        (
            json!({"code_challenge_methods_supported": ["plain"]}),
            "PKCE",
        ),
        (
            json!({"token_endpoint": "http://login.test/token"}),
            "does not use",
        ),
        (
            json!({"authorization_endpoint": "file:///bin/sh"}),
            "does not use",
        ),
        (json!({"registration_endpoint": null}), "`client_id`"),
    ] {
        changed(None, Some(issuer));
        let error = ocean.failed_sign_in(&fake, &own).await;
        assert!(error.contains(why), "{why}: {error}");
    }
    changed(None, None);
    for iss in [other.origin.as_str(), ""] {
        let error = ocean.failed_sign_in(&fake, iss).await;
        assert!(error.contains("another sign-in server"), "{error}");
    }
    assert!(fake.seen("/login/token").is_empty());
    assert!(other.state.lock().unwrap().seen.is_empty());

    // Neither is the code sent along a redirect.
    let target = format!("{}/login/token", other.origin);
    fake.set(|state| state.redirect = [("/login/token", target)].into());
    let error = ocean.failed_sign_in(&fake, &own).await;
    assert!(error.contains("307"), "{error}");
    assert!(other.state.lock().unwrap().seen.is_empty());
}

#[tokio::test]
async fn a_server_with_a_login_in_its_settings_takes_no_other() {
    let fake = Fake::start().await;
    let ocean = Ocean::new(&fake, |config| {
        config
            .headers
            .insert("Authorization".into(), "${KEY}".into());
    });
    let error = ocean.servers.begin_sign_in("fake").await.unwrap_err();
    assert!(format!("{error:#}").contains("already hold a login"));
    assert!(fake.state.lock().unwrap().seen.is_empty());
}

#[tokio::test]
async fn ten_calls_at_once_renew_an_old_login_once() {
    let fake = Fake::start().await;
    let ocean = Ocean::signed_in(&fake).await;
    fake.set(|state| state.token_delay = Duration::from_millis(100));

    // By the clock, and then because the server says so.
    let mut saved = ocean.saved();
    saved[&format!("{}/mcp", fake.origin)]["expires"] = 1.into();
    std::fs::write(ocean.file(), saved.to_string()).unwrap();
    for renewed in 1..=2 {
        let calls = (0..10).map(|_| ocean.call());
        for result in futures_util::future::join_all(calls).await {
            assert_eq!(result.unwrap(), "ran");
        }
        assert_eq!(fake.refreshes(), renewed);
        assert_eq!(fake.state.lock().unwrap().runs, 10 * renewed);
        let refresh = format!("refresh-{}", renewed + 1);
        assert!(ocean.saved().to_string().contains(&refresh));
        fake.set(|state| state.revoked = true);
    }
}

#[tokio::test]
async fn a_renewed_login_is_saved_when_the_call_that_needed_it_is_stopped() {
    let fake = Fake::start().await;
    let ocean = Ocean::signed_in(&fake).await;
    fake.set(|state| {
        state.revoked = true;
        state.token_delay = Duration::from_millis(300);
    });
    let asked = async {
        while fake.refreshes() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let old = ocean.saved();
    tokio::select! {
        result = ocean.call() => panic!("not stopped: {result:?}"),
        _ = asked => {}
    }
    // The end of the daemon waits for it.
    finish_login_renewals(LIMIT).await;
    assert_ne!(ocean.saved(), old);
    assert_eq!(ocean.call().await.unwrap(), "ran");
    assert_eq!(fake.refreshes(), 1);
}

#[tokio::test]
async fn a_login_that_has_ended_is_asked_for_once_and_needs_a_sign_in() {
    let fake = Fake::start().await;
    let ocean = Ocean::signed_in(&fake).await;
    fake.set(|state| (state.revoked, state.ended) = (true, true));
    let error = ocean.call().await.unwrap_err();
    assert!(error.contains("401"), "{error}");
    assert!(!error.contains("access-1"), "{error}");
    ocean.wait_for("needs_sign_in").await;
    // It was tried again without the login since then, after one second.
    let asked = fake.seen("/mcp").len();
    tokio::time::timeout(LIMIT, async {
        while fake.seen("/mcp").len() == asked {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(fake.refreshes(), 1);
    assert_eq!(ocean.saved(), json!({}));
    assert_eq!(fake.state.lock().unwrap().runs, 0);
}

#[tokio::test]
async fn only_a_refusal_of_the_login_itself_ends_it() {
    let fake = Fake::start().await;
    let ocean = Ocean::signed_in(&fake).await;
    // Some report every error with status 200.
    for (status, answer) in [
        (StatusCode::SERVICE_UNAVAILABLE, "busy"),
        (
            StatusCode::OK,
            r#"{"ok": false, "error": "internal_error"}"#,
        ),
        (StatusCode::BAD_REQUEST, r#"{"error": "ratelimited"}"#),
    ] {
        let answer = Some((status, answer));
        fake.set(|state| (state.revoked, state.token_answer) = (true, answer));
        let error = ocean.call().await.unwrap_err();
        assert!(error.contains("could not be renewed"), "{error}");
        fake.set(|state| state.token_answer = None);
        ocean.wait_for("ready").await;
        assert_eq!(ocean.call().await.unwrap(), "ran");
    }
    let ended = Some((
        StatusCode::OK,
        r#"{"ok": false, "error": "invalid_refresh_token"}"#,
    ));
    fake.set(|state| (state.revoked, state.token_answer) = (true, ended));
    ocean.call().await.unwrap_err();
    assert_eq!(ocean.saved(), json!({}));
}

const ALL: &[&str] = &[
    "initialize",
    "notifications/initialized",
    "tools/list",
    "tools/call",
];
const LISTS: &[&str] = ALL.split_last().unwrap().1;

#[tokio::test]
async fn a_server_that_wants_a_login_only_for_calls_needs_a_sign_in() {
    let fake = Fake::start().await;
    fake.set(|state| state.open = LISTS);
    let ocean = Ocean::new(&fake, |_| {});
    ocean.wait_for("ready").await;

    let error = ocean.call().await.unwrap_err();
    assert!(error.contains("needs a sign-in"), "{error}");
    let tested = ocean.servers.test("fake").await.unwrap();
    let expected = ("needs_sign_in", vec!["run".to_string()]);
    assert_eq!((&*tested.state, tested.tools), expected);
    assert_eq!(ocean.servers.status()[0].state, "needs_sign_in");

    // Until a call works, for whatever reason.
    fake.set(|state| state.open = ALL);
    assert_eq!(ocean.call().await.unwrap(), "ran");
    assert_eq!(ocean.servers.status()[0].state, "ready");
}

#[tokio::test]
async fn a_sign_in_succeeds_once_the_server_is_connected_with_it() {
    let fake = Fake::start().await;
    fake.set(|state| {
        state.open = LISTS;
        state.private_tool = Some("private");
        state.initialize_delay = Duration::from_millis(300);
    });
    for settings_change in [false, true] {
        let ocean = Ocean::new(&fake, |_| {});
        ocean.wait_for("ready").await;
        ocean.call().await.unwrap_err();
        let page = ocean.servers.begin_sign_in("fake").await.unwrap();
        if settings_change {
            let mut slower = ocean.config.clone();
            slower.timeout_secs = std::num::NonZeroU32::new(90);
            ocean.servers.apply(vec![slower], Default::default());
            ocean.wait_for("ready").await;
        }
        ocean.agree_to(&fake, &page).await;
        let listed = ocean.servers.status().remove(0);
        let tested = ocean.servers.test("fake").await.unwrap();
        for status in [listed, tested] {
            assert_eq!(status.state, "ready");
            assert_eq!(status.tools, ["private", "run"]);
        }
        assert_eq!(ocean.call().await.unwrap(), "ran");
    }
}

#[tokio::test]
async fn a_login_goes_to_its_own_server_and_nowhere_else() {
    let (fake, other) = (Fake::start().await, Fake::start().await);
    let target = format!("{}/mcp", other.origin);
    for target in [target.clone(), "/elsewhere".into()] {
        let ocean = Ocean::signed_in(&fake).await;
        fake.set(|state| state.redirect = [("/mcp", target)].into());
        let error = ocean.call().await.unwrap_err();
        assert!(error.contains("redirects to"), "{error}");
        fake.set(|state| state.redirect.clear());
    }
    let ocean = Ocean::signed_in(&fake).await;
    assert!(fake.seen("/elsewhere").is_empty());
    assert!(other.state.lock().unwrap().seen.is_empty());

    // The same entry with another address.
    let mut config = ocean.config.clone();
    config.url = Some(target);
    ocean.servers.apply(vec![config], Default::default());
    ocean.wait_for("needs_sign_in").await;
    let seen = &other.state.lock().unwrap().seen;
    assert!(!seen.is_empty() && seen.iter().all(|(_, login, _)| login.is_none()));
}

#[tokio::test]
async fn a_broken_file_of_logins_is_named_and_left_alone() {
    let fake = Fake::start().await;
    let ocean = Ocean::new(&fake, |_| {});
    std::fs::write(ocean.file(), "{\"token\": \"hunter2\"").unwrap();
    let servers = McpServers::new(|_| None, Logins::in_dir(ocean.dir.path()));
    servers.apply(vec![ocean.config.clone()], Default::default());
    servers.wait_for_start().await;
    let reason = servers.status().remove(0).reason.unwrap();
    assert!(reason.contains("mcp-logins.json"), "{reason}");
    assert!(!reason.contains("hunter2"), "{reason}");

    // Before the owner is asked for anything.
    let error = servers.begin_sign_in("fake").await.unwrap_err();
    assert!(format!("{error:#}").contains("mcp-logins.json"));
    let left = std::fs::read_to_string(ocean.file()).unwrap();
    assert!(left.contains("hunter2"));
}

#[tokio::test]
async fn a_sign_in_in_the_background_says_how_it_goes_and_a_new_one_takes_its_place() {
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = NonZeroU16::new(free.local_addr().unwrap().port());
    drop(free);
    let fake = Fake::start().await;
    let ocean = Ocean::new(&fake, |config| config.callback_port = port);
    let servers = &ocean.servers;
    assert_eq!(servers.sign_in_state("fake"), None);
    assert!(servers.paste("fake", "http://localhost/?state=x").is_err());
    assert!(servers.begin_sign_in("other").await.is_err());

    let first = servers.begin_sign_in("fake").await.unwrap();
    assert_eq!(first.host, "127.0.0.1");
    // Both need the same port.
    let second = servers.begin_sign_in("fake").await.unwrap();
    assert!(servers
        .paste("fake", &agree(&fake, &first.authorize_url))
        .is_err());
    assert_eq!(servers.sign_in_state("fake"), Some(SignInState::Pending));
    ocean.agree_to(&fake, &second).await;

    let third = servers.begin_sign_in("fake").await.unwrap();
    let refused = agree(&fake, &third.authorize_url).replace("code=code", "error=access_denied");
    servers.paste("fake", &refused).unwrap();
    let ended = ocean.signed_in_or_not().await;
    let refused = |message: &str| message.contains("access_denied");
    assert!(
        matches!(&ended, SignInState::Failed { message } if refused(message)),
        "{ended:?}"
    );
}

#[tokio::test]
async fn signing_out_forgets_the_login_and_ends_a_sign_in() {
    let fake = Fake::start().await;
    let ocean = Ocean::signed_in(&fake).await;
    let page = ocean.servers.begin_sign_in("fake").await.unwrap();
    assert!(ocean.servers.sign_out("fake").await.unwrap());
    assert_eq!(ocean.saved(), json!({}));
    assert_eq!(ocean.servers.status()[0].state, "needs_sign_in");
    assert_eq!(ocean.servers.sign_in_state("fake"), None);
    let agreed = agree(&fake, &page.authorize_url);
    assert!(ocean.servers.paste("fake", &agreed).is_err());
    assert!(!ocean.servers.sign_out("fake").await.unwrap());
}

#[tokio::test]
async fn a_login_that_is_just_being_saved_does_not_outlive_a_sign_out() {
    let fake = Fake::start().await;
    let ocean = Ocean::new(&fake, |_| {});
    let page = ocean.servers.begin_sign_in("fake").await.unwrap();
    let lock = std::fs::File::create(ocean.dir.path().join(".auth.json.lock")).unwrap();
    fs2::FileExt::lock_exclusive(&lock).unwrap();
    let agreed = agree(&fake, &page.authorize_url);
    ocean.servers.paste("fake", &agreed).unwrap();
    while fake.seen("/login/token").is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Now it waits for the lock.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let free = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(lock);
    };
    let (left, ()) = tokio::join!(ocean.servers.sign_out("fake"), free);
    assert!(!left.unwrap());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!ocean.file().exists());
}

#[tokio::test]
async fn a_sign_in_ends_when_its_server_is_removed_or_moves() {
    let fake = Fake::start().await;
    let ocean = Ocean::new(&fake, |_| {});
    let servers = &ocean.servers;
    let mut slower = ocean.config.clone();
    slower.timeout_secs = std::num::NonZeroU32::new(90);
    let mut moved = ocean.config.clone();
    moved.url = Some(format!("{}/other", fake.origin));
    let refused = [("fake".to_string(), "why".to_string())];
    for (configs, refused) in [
        (vec![], Default::default()),
        (vec![moved], Default::default()),
        (vec![], refused.into()),
    ] {
        servers.apply(vec![ocean.config.clone()], Default::default());
        let page = servers.begin_sign_in("fake").await.unwrap();
        servers.apply(vec![slower.clone()], Default::default());
        assert_eq!(servers.sign_in_state("fake"), Some(SignInState::Pending));

        servers.apply(configs, refused);
        assert_eq!(servers.sign_in_state("fake"), None);
        // The page is still open, and the owner agrees after all.
        let _ = reqwest::get(agree(&fake, &page.authorize_url)).await;
        assert!(!ocean.file().exists());
    }
    assert!(fake.seen("/login/token").is_empty());
}

#[tokio::test]
async fn a_test_connects_at_once_and_asks_a_ready_server_again() {
    let fake = Fake::start().await;
    let ocean = Ocean::signed_in(&fake).await;
    assert!(ocean.servers.test("other").await.is_none());
    let tested = ocean.servers.test("fake").await.unwrap();
    assert_eq!(
        (&*tested.state, tested.tools),
        ("ready", vec!["run".into()])
    );

    // It has a new tool and did not say so. The chats get it as well.
    fake.set(|state| state.new_tool = Some("new"));
    let tested = ocean.servers.test("fake").await.unwrap();
    assert_eq!(tested.tools, ["new", "run"]);
    let tools = ocean.servers.tools(&SessionContext::default()).await;
    assert_eq!(tools.len(), 2);

    // The task of the server has not noticed anything yet.
    fake.set(|state| (state.revoked, state.ended) = (true, true));
    // Nor does the next try come soon, after some that failed.
    for _ in 0..5 {
        assert_eq!(
            ocean.servers.test("fake").await.unwrap().state,
            "needs_sign_in"
        );
    }
    let login = json!({ format!("{}/mcp", fake.origin): {
        "issuer": "", "token_endpoint": "", "resource": "",
        "client": {"id": "ocean-1"}, "access": "access-1",
    }});
    std::fs::write(ocean.file(), login.to_string()).unwrap();
    fake.set(|state| state.revoked = false);
    ocean.servers.retry().await;
    assert_eq!(ocean.servers.status()[0].state, "ready");
}
