//! Ocean Surface — proxy.
//!
//! Two jobs:
//!
//! 1. Serve the compiled WASM bundle (Trunk's `dist/` directory) so a phone
//!    on the same network can load the app over HTTP without needing trunk
//!    serve running. Production deployment runs *only* this binary.
//!
//! 2. Forward STT + TTS requests to the daemon's voice endpoints so the
//!    browser never touches provider credentials. The daemon holds the
//!    xAI key; the proxy relays `/api/stt` and `/api/tts` to it.
//!
//! Run: `cargo run -p ocean-surface-proxy -- --dist ./dist --bind 0.0.0.0:8790`
//! Then point a browser at http://<host>:8790/.

#[cfg(unix)]
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use axum::{
    body::Bytes,
    extract::{Form, Path, Request, State},
    http::{header, HeaderMap, HeaderName, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower_http::{services::ServeDir, trace::TraceLayer};
use tracing_subscriber::EnvFilter;

#[path = "coding_plans.rs"]
mod coding_plans;
/// The daemon's own type for what a screen shows of an extension. This proxy
/// shows nothing itself; it only hands on those fields.
#[allow(dead_code)]
#[path = "../../../../../platform/ocean-os/crates/ocean-core/src/extensions.rs"]
mod extensions;
#[path = "sign_in.rs"]
mod sign_in;

use sign_in::{Attempt, SignIn};

const DEFAULT_DAEMON_URL: &str = "http://127.0.0.1:4780";
const DEFAULT_LIVEKIT_ROOM_ID: &str = "project:surface-main";
const DEFAULT_VOICE_PROFILE: &str = "leo";

const SESSION_COOKIE: &str = "ocean_session";
const SESSION_MAX_AGE_SECONDS: u64 = 60 * 60 * 24 * 30;
/// Marks a browser that has signed in before. It grants no access; it only
/// gives that browser its own count of failed sign-ins.
const BROWSER_COOKIE: &str = "ocean_browser";
const BROWSER_MAX_AGE_SECONDS: u64 = 60 * 60 * 24 * 400;

const CALL_PLACE_DAEMON_PATH: &str = "/v1/calls/place";

/// Shared state.
struct AppState {
    /// General-purpose client used for the reverse-proxy routes — including the
    /// long-lived SSE streams (`/v1/agent/events`, `/v1/events`) that are piped
    /// through `bytes_stream()`. It deliberately has **no** request timeout: a
    /// `reqwest` `.timeout()` covers the whole request lifetime including reading
    /// the body, which would sever those open-ended event streams mid-session.
    http: reqwest::Client,
    /// TASK-73: buffered JSON forwards use a SEPARATE client that DOES carry a
    /// timeout. Before this, every forward shared the untimed SSE client, so a
    /// wedged daemon hung each JSON passthrough indefinitely — tasks and
    /// sockets accumulated on the proxy with no upper bound and the operator
    /// saw a spinner instead of an error. SSE keeps the untimed client above
    /// (a timeout there would sever live event streams mid-session), so the
    /// split is: streams untimed by necessity, request/response bounded.
    http_json: reqwest::Client,
    voice_profile: String,
    daemon_url: String,
    default_livekit_room_id: String,
    tldraw_sync_uri: Option<String>,
    /// Google Maps JS API key, handed to the client via /api/config so the map
    /// component can load the Maps script. Maps browser keys are referrer-
    /// restricted (not secret), so client-side exposure is the intended model.
    maps_key: Option<String>,
    /// Map ID for the map's visual style (DEMO_MAP_ID by default).
    maps_map_id: String,
    /// Optional operator login. `Some((user, pass))` enables the app-owned
    /// login form and session-cookie gate. `None` = open local development.
    basic_auth: Option<(String, String)>,
    /// Signed-in sessions and the failed sign-in count.
    sign_in: SignIn,
    /// Force the session cookie's Secure attribute for public HTTPS deployments
    /// whose tunnel does not preserve a usable x-forwarded-proto header.
    secure_cookie: bool,
    /// Mode-0600 boot-bound credential minted and rotated by ocean-daemon.
    /// Read immediately before each Observatory request; never sent to the browser.
    observer_token_path: PathBuf,
    /// Mode-0600 Room operator key minted by ocean-daemon (`operator.key`).
    /// Read immediately before each owner mutation the authenticated session
    /// makes; never sent to the browser.
    operator_key_path: PathBuf,
}

impl AppState {
    /// The proxy no longer holds provider credentials — STT/TTS routes forward
    /// to the daemon, which resolves the xAI key per-request. Report routes as
    /// available; per-request errors carry credential state from the daemon.
    fn has_auth(&self) -> bool {
        true
    }
}

fn profile_home(
    home: Option<std::ffi::OsString>,
    profile: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        [home, profile]
            .into_iter()
            .flatten()
            .map(PathBuf::from)
            .find(|path| path.is_absolute())
    }
    #[cfg(not(windows))]
    {
        let _ = profile;
        home.map(PathBuf::from)
    }
}

fn current_home() -> Option<PathBuf> {
    profile_home(std::env::var_os("HOME"), std::env::var_os("USERPROFILE"))
}

fn ocean_config_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("OCEAN_CONFIG_DIR") {
        return PathBuf::from(path);
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg).join("ocean-rs");
    }
    if let Some(home) = current_home() {
        return home.join(".config").join("ocean-rs");
    }
    PathBuf::from(".ocean-rs")
}

fn session_secret_path() -> PathBuf {
    if let Some(path) = std::env::var_os("OCEAN_SURFACE_SESSION_SECRET_FILE") {
        return PathBuf::from(path);
    }
    if let Some(home) = current_home() {
        return home
            .join(".config")
            .join("ocean-surface")
            .join("session-secret");
    }
    PathBuf::from(".ocean-surface-session-secret")
}

#[cfg(unix)]
fn read_mode_0600_secret(path: &FsPath, label: &str) -> anyhow::Result<String> {
    let link = std::fs::symlink_metadata(path)
        .with_context(|| format!("{label} unavailable at {}", path.display()))?;
    if link.file_type().is_symlink() || !link.is_file() {
        anyhow::bail!("{label} must be a regular file");
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("opening {label}"))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("reading {label} metadata"))?;
    if !metadata.is_file() || metadata.mode() & 0o777 != 0o600 {
        anyhow::bail!("{label} must be a mode-0600 regular file");
    }
    let mut value = String::new();
    file.read_to_string(&mut value)
        .with_context(|| format!("reading {label}"))?;
    let value = value.trim();
    if value.is_empty() {
        anyhow::bail!("{label} is empty");
    }
    Ok(value.to_owned())
}

#[cfg(windows)]
fn read_mode_0600_secret(path: &FsPath, label: &str) -> anyhow::Result<String> {
    let mut file = ocean_observatory::auth::windows_file::open(path)
        .with_context(|| format!("opening {label}"))?;
    let mut value = String::new();
    file.read_to_string(&mut value)
        .with_context(|| format!("reading {label}"))?;
    let value = value.trim();
    if value.is_empty() {
        anyhow::bail!("{label} is empty");
    }
    Ok(value.to_owned())
}

#[cfg(unix)]
fn create_session_secret_file(path: &FsPath) -> std::io::Result<std::fs::File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(windows)]
fn create_session_secret_file(path: &FsPath) -> std::io::Result<std::fs::File> {
    ocean_observatory::auth::windows_file::create(path)
}

fn load_or_create_session_secret(path: &FsPath) -> anyhow::Result<String> {
    if path.exists() {
        return read_mode_0600_secret(path, "surface session secret");
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|e| anyhow::anyhow!("OS randomness required for session secret: {e}"))?;
    let secret = URL_SAFE_NO_PAD.encode(bytes);
    match create_session_secret_file(path) {
        Ok(mut file) => {
            file.write_all(secret.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            Ok(secret)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            read_mode_0600_secret(path, "surface session secret")
        }
        Err(error) => Err(error).with_context(|| format!("creating {}", path.display())),
    }
}

fn derive_session_token(
    credentials: Option<&(String, String)>,
    secret_path: &FsPath,
) -> anyhow::Result<String> {
    let secret = load_or_create_session_secret(secret_path)?;
    let mut digest = Sha256::new();
    digest.update(secret.as_bytes());
    if let Some((user, pass)) = credentials {
        digest.update(b"\0user\0");
        digest.update(user.as_bytes());
        digest.update(b"\0pass\0");
        digest.update(pass.as_bytes());
    }
    Ok(URL_SAFE_NO_PAD.encode(digest.finalize()))
}

/// Read the daemon-minted observer token without following symlinks. The
/// complete credential stays on the proxy side of the browser boundary.
fn read_observer_token(path: &FsPath) -> Result<String, String> {
    read_local_credential(path, "observer credential")
}

/// Read a daemon-minted local credential file without following symlinks,
/// requiring a non-empty mode-0600 regular file.
#[cfg(unix)]
fn read_local_credential(path: &FsPath, what: &str) -> Result<String, String> {
    let link =
        std::fs::symlink_metadata(path).map_err(|error| format!("{what} unavailable: {error}"))?;
    if link.file_type().is_symlink() || !link.is_file() {
        return Err(format!("{what} must be a regular file"));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| format!("{what} unavailable: {error}"))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("{what} unavailable: {error}"))?;
    if !metadata.is_file() || metadata.mode() & 0o777 != 0o600 {
        return Err(format!("{what} must be a mode-0600 regular file"));
    }
    let mut token = String::new();
    file.read_to_string(&mut token)
        .map_err(|error| format!("{what} unavailable: {error}"))?;
    let token = token.trim();
    if token.is_empty() {
        return Err(format!("{what} is empty"));
    }
    Ok(token.to_owned())
}

#[cfg(windows)]
fn read_local_credential(path: &FsPath, what: &str) -> Result<String, String> {
    read_mode_0600_secret(path, what).map_err(|_| format!("{what} unavailable"))
}

/// Header the daemon reads the Room operator credential from.
const OPERATOR_HEADER: &str = "x-ocean-operator";

/// Body ceiling for a room-attachment upload forward.
///
/// Mirrors the daemon's `MAX_ATTACHMENT_BYTES` (8 MiB) + `BODY_LIMIT_SLACK`
/// (4096) exactly. The slack is not decoration: a body a little over the cap
/// must still REACH the daemon so it comes back as the typed
/// `attachment_too_large` JSON. Capping at the cap itself would turn every
/// oversize upload into our own untyped 413, which reads to the operator as a
/// proxy bug rather than the rule it actually is. The generic
/// [`ROOMS_JSON_BODY_LIMIT`] stays where it is; a room message has no business
/// being megabytes. Ported from Risingtides-dev/ocean-surface's proxy.
const ATTACHMENT_UPLOAD_BODY_LIMIT: usize = 8 * 1024 * 1024 + 4096;

/// Body ceiling for every other persistent-rooms forward (TASK-73).
const ROOMS_JSON_BODY_LIMIT: usize = 1 << 20;

/// Which persistent-rooms request this is, because three of the shapes under
/// one wildcard route cannot be forwarded the same way.
///
/// Classified from reconstructed path SEGMENTS, never a `contains`/`ends_with`
/// probe: `{key}` is caller-supplied, so a room literally keyed `attachments`
/// or one whose key embeds `/events` would otherwise pick the wrong lane. This
/// is the idiom TASK-11 established for the SSE tail after the axum route
/// conflict; the two attachment lanes join it rather than inventing a second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RoomsPersistentShape {
    /// `GET {key}/events` — stream, never buffer.
    EventsTail,
    /// `POST {key}/attachments` — a RAW-BYTES body up to the daemon's 8 MiB
    /// cap, not JSON.
    AttachmentUpload,
    /// `GET {key}/attachments/{id}` — opaque bytes whose upstream
    /// content-type / disposition / nosniff headers ARE the security contract.
    AttachmentDownload,
    /// Everything else in the subtree: a JSON request, a JSON reply.
    Json,
}

fn rooms_persistent_shape(method: &axum::http::Method, path: &str) -> RoomsPersistentShape {
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let keyed = segments.len() >= 5
        && segments[0] == "v1"
        && segments[1] == "rooms"
        && segments[2] == "persistent"
        && !segments[3].is_empty();
    if !keyed {
        return RoomsPersistentShape::Json;
    }
    let is_get = method == axum::http::Method::GET;
    if is_get && segments.len() == 5 && segments[4] == "events" {
        RoomsPersistentShape::EventsTail
    } else if method == axum::http::Method::POST
        && segments.len() == 5
        && segments[4] == "attachments"
    {
        RoomsPersistentShape::AttachmentUpload
    } else if is_get
        && segments.len() == 6
        && segments[4] == "attachments"
        && !segments[5].is_empty()
    {
        RoomsPersistentShape::AttachmentDownload
    } else {
        RoomsPersistentShape::Json
    }
}

/// Forward an attachment download with its headers intact.
///
/// The daemon answers a content type DERIVED from the bytes (an image type or
/// `application/octet-stream`) + `X-Content-Type-Options: nosniff` +
/// `Content-Disposition: attachment` precisely so an uploader-declared
/// `text/html` can never execute on this origin. Re-stamping every buffered
/// reply `application/json` — right for the rest of the subtree — would
/// destroy all three, which would make the PROXY the stored-XSS surface the
/// daemon had carefully closed. Only those three headers are copied; the rest
/// of the response is ours.
async fn attachment_download_response(status: StatusCode, resp: reqwest::Response) -> Response {
    let mut headers = HeaderMap::new();
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_DISPOSITION,
        header::X_CONTENT_TYPE_OPTIONS,
    ] {
        if let Some(value) = resp.headers().get(&name) {
            headers.insert(name, value.clone());
        }
    }
    // A refusal (unknown attachment, malformed id) is a JSON body carrying its
    // own content type, and the copy above already moved it across. The
    // fallback is for an upstream that declared nothing at all: guess opaque,
    // never guess renderable.
    if !headers.contains_key(header::CONTENT_TYPE) {
        headers.insert(
            header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("application/octet-stream"),
        );
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            axum::http::HeaderValue::from_static("nosniff"),
        );
    }
    let bytes = match read_daemon_body(resp).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    (status, headers, bytes).into_response()
}

/// The daemon owner mutations the logged-in operator may make through this
/// origin: rename the owner (`PUT /v1/me`), decide a room run's pending
/// permission, and save a room agent's settings. Exact shapes only.
fn is_owner_mutation(method: &axum::http::Method, path: &str) -> bool {
    use axum::http::Method;
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match segments.as_slice() {
        ["v1", "me"] => method == Method::PUT,
        ["v1", "rooms", "persistent", key, "runs", run, "permission"] => {
            method == Method::POST && !key.is_empty() && !run.is_empty()
        }
        ["v1", "rooms", "persistent", key, "agents", agent, "settings"] => {
            method == Method::PUT && !key.is_empty() && !agent.is_empty()
        }
        _ => false,
    }
}

/// The Room operator credential to attach to an owner mutation. The session
/// gate has already authenticated this request as the operator's login, so
/// the proxy vouches for the owner exactly as it does for the Observatory.
/// With login disabled (`OCEAN_SURFACE_AUTH=off`) it cannot tell the owner
/// from any other client and attaches nothing: the daemon keeps refusing.
fn owner_operator_key(state: &AppState) -> Result<Option<String>, OperatorKeyUnavailable> {
    if state.basic_auth.is_none() {
        return Ok(None);
    }
    read_local_credential(&state.operator_key_path, "operator credential")
        .map(Some)
        .map_err(|error| {
            tracing::warn!(%error, path = %state.operator_key_path.display(), "operator credential unavailable");
            OperatorKeyUnavailable
        })
}

/// The operator key file could not be read; the owner mutation fails closed.
struct OperatorKeyUnavailable;

impl IntoResponse for OperatorKeyUnavailable {
    fn into_response(self) -> Response {
        // The read error carries the credential path; it is logged, never shipped.
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "operator credential unavailable",
        )
            .into_response()
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "ocean_surface_proxy=info".into()),
        )
        .init();

    let bind: SocketAddr = std::env::var("OCEAN_SURFACE_BIND")
        .unwrap_or_else(|_| "0.0.0.0:8790".into())
        .parse()
        .context("OCEAN_SURFACE_BIND must be host:port")?;

    let dist = std::env::var("OCEAN_SURFACE_DIST")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("dist"));

    let voice_profile =
        std::env::var("OCEAN_VOICE_PROFILE").unwrap_or_else(|_| DEFAULT_VOICE_PROFILE.into());
    let daemon_url =
        std::env::var("OCEAN_DAEMON_URL").unwrap_or_else(|_| DEFAULT_DAEMON_URL.into());
    let default_livekit_room_id = std::env::var("OCEAN_LIVEKIT_ROOM_ID")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_LIVEKIT_ROOM_ID.to_string());
    let tldraw_sync_uri = std::env::var("OCEAN_TLDRAW_SYNC_URI")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    // Google Maps JS API key for the map component. An explicit, non-empty
    // environment value enables maps; absence is safe and leaves the component
    // on its existing unavailable notice. Never ship an organization-owned
    // default key in the public source tree or release bundle.
    let maps_key = std::env::var("GOOGLE_MAPS_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if maps_key.is_some() {
        tracing::info!("Google Maps key resolved; map component enabled");
    }
    // Map ID controls the map's visual style. Defaults to DEMO_MAP_ID (works
    // with advanced markers + Places UI Kit out of the box). Set
    // GOOGLE_MAPS_MAP_ID to your custom styled map id to skin it.
    let maps_map_id = std::env::var("GOOGLE_MAPS_MAP_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "DEMO_MAP_ID".to_string());

    // Operator login. Credentials come from the environment — never hardcoded,
    // since this binds to 0.0.0.0 behind a public tunnel. The browser exchanges
    // them once for an HttpOnly session cookie; unlike an HTTP Basic challenge,
    // that session survives standalone iOS/Chrome PWA launches reliably.
    let basic_auth = if std::env::var("OCEAN_SURFACE_AUTH").as_deref() == Ok("off") {
        tracing::warn!("operator login DISABLED (OCEAN_SURFACE_AUTH=off)");
        None
    } else {
        let user = std::env::var("OCEAN_SURFACE_USER")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let pass = std::env::var("OCEAN_SURFACE_PASS")
            .ok()
            .filter(|s| !s.trim().is_empty());
        match (user, pass) {
            (Some(user), Some(pass)) => {
                tracing::info!("operator session login enabled");
                Some((user, pass))
            }
            _ => {
                panic!(
                    "operator login is on but OCEAN_SURFACE_USER / OCEAN_SURFACE_PASS \
                     are not set. Set both, or OCEAN_SURFACE_AUTH=off for trusted localhost."
                );
            }
        }
    };

    // Public tunnels may terminate HTTPS without preserving a usable
    // x-forwarded-proto header. This switch controls cookie transport hygiene
    // only; it is deliberately not an origin or device allowlist.
    let secure_cookie = match std::env::var("OCEAN_SURFACE_COOKIE_SECURE") {
        Ok(value) if value.eq_ignore_ascii_case("on") => true,
        Ok(value) if value.eq_ignore_ascii_case("off") => false,
        Ok(value) => {
            anyhow::bail!("OCEAN_SURFACE_COOKIE_SECURE must be 'on' or 'off', got {value:?}")
        }
        Err(std::env::VarError::NotPresent) => false,
        Err(std::env::VarError::NotUnicode(_)) => {
            anyhow::bail!("OCEAN_SURFACE_COOKIE_SECURE must be valid UTF-8")
        }
    };

    // Bind before opening the sign-in state, so a start that fails because the
    // port is taken leaves that state alone.
    let listener = tokio::net::TcpListener::bind(bind).await?;

    // Sessions survive deploys so an installed PWA remains signed in. The
    // mode-0600 server secret never reaches the browser; rotating the configured
    // username or password changes the derived token and ends prior sessions.
    let secret_path = session_secret_path();
    let login_token = derive_session_token(basic_auth.as_ref(), &secret_path)?;
    let sign_in = if basic_auth.is_some() {
        SignIn::open(
            sign_in::state_path(&secret_path),
            &login_token,
            Box::new(sign_in::unix_now),
        )
    } else {
        SignIn::in_memory(&login_token)
    };

    let observer_token_path = std::env::var_os("OCEAN_OBSERVER_TOKEN_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| ocean_config_dir().join("observatory-token"));
    let operator_key_path = std::env::var_os("OCEAN_OPERATOR_KEY_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| ocean_config_dir().join("operator.key"));

    let mut http_json = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(JSON_FORWARD_TIMEOUT);
    if is_on_this_computer(&daemon_url) {
        // Requests can carry the owner's key, which no proxy of the system needs to see.
        http_json = http_json.no_proxy();
    }

    let state = Arc::new(AppState {
        // TASK-71: never follow upstream redirects. A redirect-following
        // reverse proxy is an SSRF primitive waiting on a daemon-side 3xx —
        // the daemon returns none today, but this boundary should not depend
        // on that staying true.
        http: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("reqwest client with no-redirect policy should build"),
        http_json: http_json.build().expect("reqwest json client should build"),
        voice_profile,
        daemon_url,
        default_livekit_room_id,
        tldraw_sync_uri,
        basic_auth,
        sign_in,
        secure_cookie,
        maps_key,
        maps_map_id,
        observer_token_path,
        operator_key_path,
    });

    let app = build_app(state, &dist);

    tracing::info!(?bind, dist = %dist.display(), "ocean-surface-proxy listening");
    axum::serve(listener, app).await?;
    Ok(())
}

/// Build the full production proxy router backed by `daemon_url` and `dist`
/// for cross-layer contract tests. Uses the same `AppState` client policies,
/// session-cookie gate, trace layer, and route table as the shipped binary.
#[allow(dead_code)]
pub fn build_contract_test_app(
    daemon_url: impl Into<String>,
    session_token: impl Into<String>,
    dist: &FsPath,
) -> Router {
    let state = Arc::new(AppState {
        http: reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("reqwest client with no-redirect policy should build"),
        http_json: reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(JSON_FORWARD_TIMEOUT)
            .build()
            .expect("reqwest json client should build"),
        voice_profile: DEFAULT_VOICE_PROFILE.to_string(),
        daemon_url: daemon_url.into(),
        default_livekit_room_id: DEFAULT_LIVEKIT_ROOM_ID.to_string(),
        tldraw_sync_uri: None,
        basic_auth: Some(("ocean".to_string(), "surface".to_string())),
        sign_in: SignIn::in_memory(&session_token.into()),
        secure_cookie: false,
        maps_key: None,
        maps_map_id: "DEMO_MAP_ID".to_string(),
        observer_token_path: dist.join("observatory-token"),
        operator_key_path: dist.join("operator.key"),
    });
    build_app(state, dist)
}

/// The full production router. Extracted from `main` so tests can exercise the
/// REAL route table (a synthetic router that registers routes inside the test
/// proves nothing — deleting a production route would leave it green).
fn build_app(state: Arc<AppState>, dist: &std::path::Path) -> Router {
    Router::new()
        .route("/health", get(health))
        // TASK-74: CSP violation sink. Without somewhere to report, the
        // report-only policy from TASK-72 is decorative — browsers log to
        // their own console and nobody ever sees it. This turns it into
        // operator-visible signal, which is the prerequisite for deciding
        // what a real enforced script-src can safely contain.
        .route("/csp-report", post(csp_report))
        .route("/login", get(login_page).post(login_submit))
        .route("/logout", post(logout))
        .route("/api/config", get(config))
        .route("/api/stt", post(stt))
        .route("/api/tts", post(tts))
        // Reverse-proxy the daemon's agent API so a remote browser (phone via
        // the tunnel) talks to the daemon through this same origin — no
        // hardcoded localhost, no mixed-content. The daemon stays bound to
        // 127.0.0.1 and is never exposed directly.
        .route("/v1/agent/turns", post(proxy_turns))
        .route("/v1/agent/events", get(proxy_events))
        // Read-only, metadata-safe Observatory contract. The proxy injects the
        // daemon's rotating local credential on the server-side hop; browsers
        // never receive the token or signing secret.
        .route("/v1/observatory/snapshot", get(proxy_observatory))
        .route("/v1/observatory/events", get(proxy_observatory))
        .route("/v1/observatory/replay", get(proxy_observatory))
        // Control stream + permission decision (OCEAN-135/136). The web UI opens
        // GET /v1/events (the CONTROL stream that carries permission_request
        // cards) and answers a prompt by POSTing
        // /v1/permissions/{id}/decision. Without these reverse-proxy routes both
        // fell through to ServeDir → 404, so on the phone/tunnel surface a
        // permission-gated tool call hung the turn forever (the card never
        // arrived) and Allow/Deny never reached the daemon. /v1/events streams
        // like /v1/agent/events; the decision route forwards body + the {id}.
        .route("/v1/events", get(proxy_event_stream))
        .route("/v1/permissions", get(proxy_permissions_snapshot))
        .route(
            "/v1/permissions/{id}/decision",
            post(proxy_permission_decision),
        )
        .route(
            "/v1/agent/sessions",
            get(proxy_sessions).post(proxy_sessions_post),
        )
        .route("/v1/sessions/{id}", get(proxy_session_detail))
        // What the turns of a chat changed in its project, and taking that back.
        .route("/v1/sessions/{id}/changes", get(proxy_session_changes))
        .route("/v1/sessions/{id}/undo", post(proxy_session_undo))
        .route("/v1/agent/sessions/{id}", get(proxy_agent_session_detail))
        // Model picker + halt button reach the daemon through this origin too.
        .route("/v1/models", get(proxy_models))
        .route("/v1/model", get(proxy_model_get).post(proxy_model_set))
        // Agent identity picker (TASK-9/TASK-11): surfaces call GET /v1/agents
        // same-origin; the proxy forwards to the daemon and returns the JSON list.
        .route("/v1/agents", get(proxy_agents))
        // Installed extensions, to read. No route that changes one is here: the
        // daemon takes a change from a terminal on its own machine only.
        .route("/v1/extensions", get(proxy_extensions))
        // Daemon owner identity (team-platform P2): every room author derives
        // from it; the browser never mints an identity.
        .route("/v1/me", get(proxy_me_get).put(proxy_me_put))
        // Coding plans (web identity M3): this daemon's Claude/Codex plan
        // logins, operator key attached server side. Exact shapes; see
        // `coding_plans`.
        .route("/v1/auth/providers", get(proxy_coding_plans))
        .route(
            "/v1/auth/providers/{*rest}",
            get(proxy_coding_plans)
                .post(proxy_coding_plans)
                .delete(proxy_coding_plans),
        )
        .route("/v1/fs/dirs", get(proxy_fs_dirs))
        // Routes the surface has always called and the daemon has always
        // served, which this table simply never carried. In the shipped PWA
        // `daemon_url` is empty, so every one of these was same-origin, missed
        // the allow-list, and fell through to ServeDir — a 404 with an empty
        // body that each caller decodes as "nothing here". See
        // `every_surface_v1_path_is_routed` for the guard that keeps this
        // table honest from here on.
        .route("/v1/fs/file", get(proxy_fs_file))
        .route("/v1/agent/history/search", get(proxy_history_search))
        .route("/v1/repo/github/{project_id}/pulls", get(proxy_repo_github))
        .route(
            "/v1/repo/github/{project_id}/pulls/{number}",
            get(proxy_repo_github),
        )
        .route(
            "/v1/repo/github/{project_id}/pulls/{number}/reviews",
            get(proxy_repo_github),
        )
        .route(
            "/v1/repo/github/{project_id}/head-sha/{sha}/checks",
            get(proxy_repo_github),
        )
        .route(
            "/v1/repo/github/{project_id}/commits",
            get(proxy_repo_github),
        )
        .route(
            "/v1/projects",
            get(proxy_projects_list).post(proxy_projects_create),
        )
        .route(
            "/v1/projects/{id}",
            get(proxy_project_get)
                .patch(proxy_project_patch)
                .delete(proxy_project_delete),
        )
        // Persistent Rooms lifecycle (OCEAN-65/107/120). The Rooms UI talks to
        // these same-origin; without these reverse-proxy routes every rooms
        // request fell through to ServeDir → 404 (empty body) → the UI's
        // resp.json() choked with "EOF while parsing a value" and the whole
        // Rooms feature was dead on web. The `/persistent` literal route covers
        // list (GET) + create (POST); the wildcard catch-all covers every
        // sub-path (room get, participants join/leave, messages, transcript,
        // event stream) forwarding method + body + query. The handler internally
        // branches on the exact GET `{key}/events` shape to stream through
        // sse_stream_response rather than buffering (TASK-11 axum route conflict
        // fix: {key}/events and {*rest} cannot coexist at the same prefix).
        // Declared BEFORE the livekit-token route so the `persistent` segment is
        // matched as a literal, never swallowed by the `{room_id}` capture —
        // though the two are distinct subtrees either way.
        .route(
            "/v1/rooms/persistent",
            get(proxy_rooms_persistent).post(proxy_rooms_persistent),
        )
        .route(
            "/v1/rooms/persistent/{*rest}",
            get(proxy_rooms_persistent)
                .post(proxy_rooms_persistent)
                .patch(proxy_rooms_persistent)
                .put(proxy_rooms_persistent)
                .delete(proxy_rooms_persistent),
        )
        // The owner's cross-room mentions inbox (team-platform P6) sits
        // outside `/v1/rooms/persistent/{key}` so it never shadows a room
        // keyed `inbox`; same buffered forwarder.
        .route("/v1/rooms/inbox", get(proxy_rooms_persistent))
        .route("/v1/rooms/changes", get(proxy_event_stream))
        // What changed in an agent folder. Read only: the native shell approves it.
        .route(
            "/v1/rooms/agents/{package_id}/renewal",
            get(proxy_rooms_persistent),
        )
        .route(
            "/v1/rooms/{room_id}/livekit-token",
            post(proxy_livekit_token),
        )
        .route("/v1/requests", get(proxy_requests))
        .route("/v1/requests/{id}/cancel", post(proxy_cancel))
        .route("/v1/requests/{id}/start", post(proxy_start))
        .route("/v1/running", get(proxy_running))
        .route("/v1/status", get(proxy_status))
        // Commands in the background. What they printed is not passed on, because
        // the app does not show it.
        .route("/v1/jobs", get(proxy_jobs))
        .route("/v1/jobs/{n}/stop", post(proxy_job_stop))
        // The browser pane is same-origin on the PWA: relay its long-lived
        // daemon screencast and bounded input through the existing session
        // auth boundary. Keep these as exact routes; this is not a wildcard
        // daemon forwarder.
        .route("/v1/browser/screencast", get(proxy_browser_screencast))
        .route("/v1/browser/input", post(proxy_browser_input))
        // Computers view: the browser-pool box list and operator takeover of
        // one box. The list carries each box's noVNC URLs (secret in the
        // fragment), so it stays behind the same session gate; takeover
        // carries the operator key like the owner mutations.
        .route("/v1/browser/boxes", get(proxy_browser_boxes))
        .route(
            "/v1/browser/boxes/{session_id}/takeover",
            post(proxy_browser_takeover).delete(proxy_browser_takeover),
        )
        // Component interaction events (kanban click / form submit) flow from a
        // remote surface back to the daemon through this origin too, so a phone
        // via the tunnel can drive interactive components (OCEAN-62c).
        .route("/v1/component/event", post(proxy_component_event))
        // Outbound call placement (POST /v1/calls/place → daemon passthrough).
        .route("/v1/calls/place", post(proxy_call_place))
        // Realtime voice chat (voice phases 2/3): the browser asks the daemon
        // to mint an ephemeral OpenAI Realtime client secret same-origin, then
        // talks WebRTC directly to OpenAI. The voice agent's handoff notes are
        // appended into the chat session through this origin too.
        .route(
            "/v1/voice/realtime/client-secret",
            post(proxy_realtime_client_secret),
        )
        // Provider-ordered realtime session (codex-plan answer SDP, or the
        // openai-api client-secret fallback): the browser posts its SDP offer
        // here same-origin and branches on the provider the daemon names.
        .route("/v1/voice/realtime/session", post(proxy_realtime_session))
        .route(
            "/v1/agent/sessions/{id}/messages",
            post(proxy_session_message_append),
        )
        .route("/v1/agent/sessions/{id}/steer", post(proxy_session_steer))
        .route(
            "/v1/agent/sessions/{id}/config",
            get(proxy_session_config).patch(proxy_session_config_change),
        )
        // Longhouse council CONTROL endpoints (convene / demo) reach the daemon
        // through this origin, so the native in-app council surface can drive a
        // real council same-origin (e.g. POST /v1/longhouse/demo). The resulting
        // council events arrive back on /v1/agent/events as
        // extension=="longhouse" frames, which the surface now captures natively.
        .route(
            "/v1/longhouse/{*rest}",
            get(proxy_longhouse).post(proxy_longhouse),
        )
        // The Game Boy "longhouse" deck (/ui/council, /longhouse.html), its
        // `council_deck` handler, and the embedded `COUNCIL_DECK_HTML` const
        // were removed when the council modal went native — the iframe body was
        // swapped for the in-app Leptos council component fed by the daemon's
        // captured longhouse payloads.
        .fallback_service(ServeDir::new(dist).append_index_html_on_directories(true))
        // Set Cache-Control on static-file responses so a CDN / tunnel can never
        // wedge the app on a stale shell again (OCEAN — "blank pane / 11-minute
        // load"). The shell + sw.js + manifest are `no-cache, no-store,
        // must-revalidate` so a new deploy / new worker is always fetched fresh;
        // hashed, content-addressed assets are `immutable`. The middleware
        // leaves API / proxy / SSE routes (and `.wasm`, owned by `wasm_headers`
        // below) untouched. It sits OUTSIDE the auth gate so it only ever
        // decorates responses that were already allowed.
        .layer(middleware::from_fn(static_cache_headers))
        // Fix the headers on the compiled `.wasm` asset. ServeDir guesses
        // `application/wasm` itself, but the deployed page once broke because
        // (1) Chrome aborted the wasm preload while Trunk emitted an
        // `integrity` attribute on it (see Trunk.toml's `no_sri` note —
        // "integrity … ignored for preload destinations … credentials mode
        // does not match"), observed alongside tunnel `content-encoding:
        // zstd`, and (2) the immutable hashed asset wasn't marked cacheable.
        // SRI/preload integrity is now disabled at build time (`no_sri` in
        // Trunk.toml), so a CDN-applied `content-encoding` is safe — and
        // wanted: it turns the ~3.7 MB optimized wasm into a ~1 MB transfer.
        // This post-response layer forces `Content-Type: application/wasm`
        // and `Cache-Control: public, max-age=31536000, immutable` (no
        // `no-transform`, so Cloudflare MAY compress the body). Declared AFTER
        // `static_cache_headers` so it owns the final `.wasm` response
        // headers; it runs AFTER routing/ServeDir so it only touches the
        // actual file response; non-wasm paths pass through untouched.
        .layer(middleware::from_fn(wasm_headers))
        // Security headers decorate the login document and application shell.
        .layer(middleware::from_fn(security_headers))
        // Auth-off only: a cross-site browser source may not mutate anything
        // under /v1/ or /api/. Listed before — so it runs INSIDE — the session
        // gate: it sees exactly the requests that gate admitted.
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_off_cross_site_gate,
        ))
        // App-owned session auth deliberately does not emit WWW-Authenticate:
        // browser-native Basic prompts loop in standalone iOS PWAs. Navigations
        // redirect to /login; API calls receive a plain 401.
        .layer(middleware::from_fn_with_state(
            state.clone(),
            session_auth_gate,
        ))
        // TASK-73: no CORS layer in the deployed topology. The app is served
        // by this same proxy and `config_payload` deliberately hands the client
        // an empty daemon_url so it never goes cross-origin — permissive() was
        // dev convenience that also answered preflights BEFORE the auth gate
        // and stamped `*` onto 401s. Nothing legitimate needs it; a future
        // genuine cross-origin consumer should get a narrow allow-list here,
        // not a blanket permit.
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Resources that are safe before login. API namespaces are never public.
fn is_public_boot_asset(path: &str) -> bool {
    if path.starts_with("/v1/") || path.starts_with("/api/") {
        return false;
    }

    path == "/login"
        || path == "/health"
        || path == "/csp-report"
        || path == "/manifest.webmanifest"
        || path == "/sw.js"
        || path == "/favicon.ico"
        || path == "/apple-touch-icon.png"
        || path.starts_with("/icon-")
        || path.starts_with("/brand/")
        || path.starts_with("/fonts/")
        || is_hashed_asset(path)
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .map(str::trim)
        .find_map(|part| {
            part.split_once('=')
                .filter(|(key, _)| *key == name)
                .map(|(_, value)| value)
        })
}

fn has_valid_session(state: &AppState, headers: &HeaderMap) -> bool {
    let Some(provided) = cookie_value(headers, SESSION_COOKIE) else {
        return false;
    };
    state.sign_in.has_session(provided)
}

fn basic_credentials(headers: &HeaderMap) -> Option<(String, String)> {
    let encoded = headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Basic ")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    let (user, pass) = std::str::from_utf8(&bytes).ok()?.split_once(':')?;
    Some((user.to_owned(), pass.to_owned()))
}

/// The one check of the operator's password, so the login form and HTTP Basic
/// share one limit on failed attempts.
fn check_password(state: &AppState, headers: &HeaderMap, user: &str, pass: &str) -> Attempt {
    let Some((want_user, want_pass)) = state.basic_auth.as_ref() else {
        return Attempt::Accepted;
    };
    let browser = cookie_value(headers, BROWSER_COOKIE);
    state.sign_in.attempt(browser, || {
        let user_ok = constant_time_eq(user.as_bytes(), want_user.as_bytes());
        let pass_ok = constant_time_eq(pass.as_bytes(), want_pass.as_bytes());
        user_ok & pass_ok
    })
}

fn sign_in_paused(seconds: u64, body: impl IntoResponse) -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::RETRY_AFTER, seconds.to_string())],
        body,
    )
        .into_response()
}

async fn session_auth_gate(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    if state.basic_auth.is_none()
        || is_public_boot_asset(req.uri().path())
        || has_valid_session(&state, req.headers())
    {
        return next.run(req).await;
    }
    // Keep scripted/smoke clients compatible during migration, but never
    // challenge a browser for Basic credentials.
    if let Some((user, pass)) = basic_credentials(req.headers()) {
        match check_password(&state, req.headers(), &user, &pass) {
            Attempt::Accepted => return next.run(req).await,
            Attempt::Paused { seconds } => {
                return sign_in_paused(seconds, "too many failed sign-in attempts")
            }
            Attempt::Wrong => {}
        }
    }

    let is_navigation = req.method() == axum::http::Method::GET
        && req
            .headers()
            .get(header::ACCEPT)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("text/html"));
    if is_navigation {
        return Redirect::to("/login").into_response();
    }
    (StatusCode::UNAUTHORIZED, "authentication required").into_response()
}

/// True when `host` (a Host header or URI authority, port optional) names
/// this machine: `localhost`, or a loopback IPv4/IPv6 literal.
fn is_loopback_authority(host: &str) -> bool {
    let Ok(authority) = host.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    let authority_host = authority.host().trim_matches(['[', ']']);
    authority_host.eq_ignore_ascii_case("localhost")
        || authority_host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

fn is_on_this_computer(daemon_url: &str) -> bool {
    let url = reqwest::Url::parse(daemon_url);
    url.is_ok_and(|url| url.host_str().is_some_and(is_loopback_authority))
}

/// In auth-off localhost development an ambient browser request has no
/// session secret to distinguish it from a cross-site form or fetch. A
/// mutation therefore accepts browser source headers only when every supplied
/// Origin/Referer names the exact loopback Host that received the request.
/// Headerless clients remain admitted for local scripts and CLIs.
fn auth_off_mutation_source_allowed(headers: &HeaderMap) -> bool {
    let origin = headers.get(header::ORIGIN);
    let referer = headers.get(header::REFERER);
    if origin.is_none() && referer.is_none() {
        return true;
    }

    let Some(host) = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    if !is_loopback_authority(host) {
        return false;
    }

    [origin, referer].into_iter().flatten().all(|value| {
        let Ok(source) = value.to_str() else {
            return false;
        };
        let Ok(uri) = source.parse::<axum::http::Uri>() else {
            return false;
        };
        matches!(uri.scheme_str(), Some("http" | "https"))
            && uri.authority().is_some_and(|source_authority| {
                source_authority.as_str().eq_ignore_ascii_case(host)
            })
    })
}

/// Auth-off cross-site gate for every state-changing proxied request.
///
/// With auth off there is no session secret, so an ambient browser request
/// from a hostile page is indistinguishable from the operator's own tab — and
/// every POST under `/v1/` and `/api/` is reachable WITHOUT a CORS preflight:
/// a `<form method=POST>` or a `no-cors` fetch sends it, and the forwarders
/// stamp `application/json` on whatever body arrives. Closing a room needs no
/// body at all. So every non-GET/HEAD request in the proxied namespaces must
/// pass [`auth_off_mutation_source_allowed`]; the refusal is
/// `403 {"ok":false,"error":"cross_site_mutation_refused"}`.
///
/// Auth-on mode is not gated here: its session cookie is `SameSite=Strict`,
/// so a cross-site request arrives without it and the auth gate answers 401.
/// `/csp-report`, `/login` and `/logout` sit outside both namespaces on
/// purpose: a report sink must accept whatever the browser sends it, and the
/// login pair carries no daemon authority.
async fn auth_off_cross_site_gate(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let method = req.method();
    let path = req.uri().path();
    let guarded = state.basic_auth.is_none()
        && method != axum::http::Method::GET
        && method != axum::http::Method::HEAD
        && (path.starts_with("/v1/") || path.starts_with("/api/"));
    if guarded && !auth_off_mutation_source_allowed(req.headers()) {
        return (
            StatusCode::FORBIDDEN,
            [(header::CONTENT_TYPE, "application/json")],
            Bytes::from_static(br#"{"ok":false,"error":"cross_site_mutation_refused"}"#),
        )
            .into_response();
    }
    next.run(req).await
}

#[derive(Deserialize)]
struct LoginForm {
    username: String,
    password: String,
}

fn first_forwarded_value<'a>(headers: &'a HeaderMap, name: &'static str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn request_is_https(headers: &HeaderMap, secure_cookie: bool) -> bool {
    secure_cookie
        || first_forwarded_value(headers, "x-forwarded-proto")
            .is_some_and(|value| value.eq_ignore_ascii_case("https"))
}

fn login_html(error: Option<&str>) -> Html<String> {
    let error_message = error.map_or_else(String::new, |message| {
        format!("<p class=\"error\" role=\"alert\">{message}</p>")
    });
    Html(format!(
        r##"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1,viewport-fit=cover"><meta name="theme-color" content="#060606"><title>Sign in · Ocean</title>
<style>
*{{box-sizing:border-box}}html,body{{min-height:100%;margin:0}}body{{display:grid;place-items:center;background:#060606;color:#fafcff;font:15px Poppins,system-ui,-apple-system,sans-serif;padding:calc(24px + env(safe-area-inset-top)) 24px calc(24px + env(safe-area-inset-bottom))}}main{{width:min(100%,380px);padding:32px;border:1px solid #272b31;border-radius:24px;background:#0d0f12;box-shadow:0 24px 80px #000}}img{{display:block;width:72px;height:72px;margin:0 auto 20px}}h1{{margin:0;text-align:center;font-size:28px}}.sub{{color:#aab2bd;text-align:center;margin:8px 0 28px}}label{{display:block;color:#d6dbe2;font-size:13px;margin:16px 0 7px}}input{{width:100%;border:1px solid #343a43;border-radius:12px;background:#08090b;color:#fafcff;padding:13px 14px;font:inherit;outline:none}}input:focus{{border-color:#00d7d7;box-shadow:0 0 0 3px #00d7d722}}button{{width:100%;border:0;border-radius:12px;margin-top:22px;padding:13px;background:#00d7d7;color:#03181a;font:600 15px inherit;cursor:pointer}}.error{{border:1px solid #673b3b;border-radius:10px;background:#251414;color:#ffb9b9;padding:10px 12px;font-size:13px}}.note{{color:#77818d;text-align:center;font-size:12px;margin:18px 0 0}}
</style></head><body><main><img src="/brand/master-1024.png" alt=""><h1>Ocean</h1><p class="sub">Sign in to your private surface.</p>{error_message}<form method="post" action="/login"><label for="username">Username</label><input id="username" name="username" autocomplete="username" autocapitalize="none" spellcheck="false" required maxlength="256"><label for="password">Password</label><input id="password" name="password" type="password" autocomplete="current-password" required maxlength="256"><button type="submit">Continue</button></form><p class="note">Credentials stay between this device and your Ocean proxy.</p></main></body></html>"##
    ))
}

async fn login_page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if state.basic_auth.is_none() || has_valid_session(&state, &headers) {
        return Redirect::to("/").into_response();
    }
    login_html(None).into_response()
}

async fn login_submit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Response {
    if state.basic_auth.is_none() {
        return Redirect::to("/").into_response();
    }
    // Username and password are the complete login gate. Do not reject valid
    // credentials based on Origin, Host, forwarding headers, device identity,
    // or tunnel topology; those transport details are not authentication.
    match check_password(&state, &headers, &form.username, &form.password) {
        Attempt::Accepted => {}
        Attempt::Wrong => {
            tokio::time::sleep(std::time::Duration::from_millis(750)).await;
            let page = login_html(Some("That username or password was not accepted."));
            return (StatusCode::UNAUTHORIZED, page).into_response();
        }
        Attempt::Paused { seconds } => {
            let wait = match seconds.div_ceil(60) {
                1 => "a minute".to_string(),
                minutes => format!("{minutes} minutes"),
            };
            let message =
                format!("Too many failed attempts. Sign-in is paused; try again in {wait}.");
            return sign_in_paused(seconds, login_html(Some(&message)));
        }
    }

    let secure = if request_is_https(&headers, state.secure_cookie) {
        "; Secure"
    } else {
        ""
    };
    let (session, browser) = state
        .sign_in
        .start_session(cookie_value(&headers, BROWSER_COOKIE));
    let mut response = Redirect::to("/").into_response();
    for cookie in [
        format!("{SESSION_COOKIE}={session}; Path=/; HttpOnly; SameSite=Strict; Max-Age={SESSION_MAX_AGE_SECONDS}{secure}"),
        format!("{BROWSER_COOKIE}={browser}; Path=/login; HttpOnly; SameSite=Strict; Max-Age={BROWSER_MAX_AGE_SECONDS}{secure}"),
    ] {
        response.headers_mut().append(
            header::SET_COOKIE,
            cookie
                .parse()
                .expect("sign-in cookie must be a valid header"),
        );
    }
    response
}

async fn logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(token) = cookie_value(&headers, SESSION_COOKIE) {
        state.sign_in.end_session(token);
    }
    let secure = if request_is_https(&headers, state.secure_cookie) {
        "; Secure"
    } else {
        ""
    };
    let mut response = Redirect::to("/login").into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        format!("{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0{secure}")
            .parse()
            .expect("expired cookie must be a valid header"),
    );
    response
}

/// Header value: long-lived and immutable. Deliberately WITHOUT
/// `no-transform`: with SRI disabled at build time (`no_sri` in Trunk.toml)
/// a `content-encoding` applied by the tunnel can no longer abort the wasm
/// preload (there is no integrity attribute left to mismatch), and
/// compressing the module is a large win on slow links.
const WASM_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";

/// Response post-processor: for any request whose path ends in `.wasm`, force
/// the correct MIME (`application/wasm`, required for `instantiateStreaming`)
/// and the immutable cache policy above.
/// Everything else passes through unchanged. This is the primary fix for the
/// blank deployed page — see the layer registration in `main` for the full
/// root-cause writeup.
/// Baseline security response headers (TASK-72).
///
/// The surface renders untrusted model output on the same origin that holds
/// the operator's basic-auth session — and that session is the only thing
/// between the internet and a daemon with no auth of its own. Before this,
/// the proxy set no security headers at all.
///
/// Split deliberately into ENFORCED and REPORT-ONLY:
///
/// Enforced here are the headers that cannot break a working app —
/// `nosniff` (ServeDir already sends correct types), `no-referrer` (nothing
/// depends on outbound Referer), `frame-ancestors 'none'` (the app is never
/// framed; this is the clickjacking guard for an authenticated session),
/// `base-uri 'self'` (a `<base>` injected into rendered output cannot
/// re-root relative URLs), and `object-src 'none'`.
///
/// CSP proper ships REPORT-ONLY, and the reason is worth stating plainly: the
/// Trunk-generated shell carries large INLINE `<script>` blocks (LiveKit
/// wiring, social embeds), so an enforcing policy would need
/// `script-src 'unsafe-inline'` — which defeats most of what CSP is for. The
/// honest fix is nonce- or hash-based script-src, which means rewriting the
/// shell at build time; that is follow-up work, not a header change. Until
/// then Report-Only tells us exactly what a real policy would break without
/// risking a blank app for the operator.
///
/// The allow-list reflects what the bundle actually loads today: jsdelivr
/// (livekit-client ESM), tiktok/instagram embed scripts, Google Maps JS, and
/// `wss:` for LiveKit rooms whose URL is server-supplied per token.
async fn security_headers(req: Request, next: Next) -> Response {
    // API/proxy/SSE responses are JSON or event streams — a document CSP is
    // meaningless there, and skipping them keeps this off the hot paths.
    let path = req.uri().path().to_string();
    let is_api = path.starts_with("/v1/") || path.starts_with("/api/");
    let mut resp = next.run(req).await;
    if is_api {
        return resp;
    }
    let headers = resp.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        header::HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        header::HeaderValue::from_static(CSP_ENFORCED),
    );
    headers.insert(
        header::HeaderName::from_static("content-security-policy-report-only"),
        header::HeaderValue::from_static(CSP_REPORT_ONLY),
    );
    resp
}

/// Enforced directives only — chosen because none of them can break a working
/// page. Notably absent: `script-src`/`default-src` (see `security_headers`).
const CSP_ENFORCED: &str = "frame-ancestors 'none'; base-uri 'self'; object-src 'none'";

/// The policy we WANT, shipped observe-only until inline scripts get nonces.
/// `'unsafe-inline'` appears here on purpose: it documents the current gap
/// rather than hiding it, so violation reports show what else would break.
const CSP_REPORT_ONLY: &str = "default-src 'self'; \
     script-src 'self' 'wasm-unsafe-eval' 'unsafe-inline' https://cdn.jsdelivr.net https://www.tiktok.com https://www.instagram.com https://maps.googleapis.com https://*.gstatic.com; \
     style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; \
     img-src 'self' data: blob: https:; \
     media-src 'self' data: blob:; \
     font-src 'self' data: https://fonts.gstatic.com; \
     connect-src 'self' wss: https://maps.googleapis.com https://*.gstatic.com; \
     worker-src 'self' blob:; \
     frame-src https://www.tiktok.com https://www.instagram.com; \
     frame-ancestors 'none'; base-uri 'self'; object-src 'none'; \
     report-uri /csp-report";

async fn wasm_headers(req: Request, next: Next) -> Response {
    let is_wasm = req.uri().path().ends_with(".wasm");
    let mut resp = next.run(req).await;
    if is_wasm && resp.status().is_success() {
        let headers = resp.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/wasm"),
        );
        headers.insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static(WASM_CACHE_CONTROL),
        );
    }
    resp
}

/// Cache-Control gate for static files (the `ServeDir` fallback).
///
/// Root cause of the "blank pane / 11-minute load": a wedged service worker
/// pinned a stale shell. A long-lived HTTP cache on `sw.js` / the HTML shell is
/// exactly how an old worker gets stuck — so we pin the cache policy here at the
/// origin instead of trusting `ServeDir`'s (header-less) defaults or whatever a
/// tunnel/CDN decides on its own:
///
///   • HTML shell, `sw.js`, and `manifest.webmanifest` → `no-cache, no-store,
///     must-revalidate` (+ `Pragma: no-cache`). These have no content hash, so
///     they MUST be revalidated on every load; this guarantees a fresh deploy /
///     a fresh worker is always picked up and an old one can never pin itself.
///   • Hashed, content-addressed assets (`*-<hash>.{js,wasm,css}`) →
///     `public, max-age=31536000, immutable`. Their bytes never change for a
///     given URL (a new build emits a new filename), so caching them forever is
///     safe and fast.
///   • Everything else → a short `max-age=300` with revalidation.
async fn static_cache_headers(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();

    // Only decorate static-file responses. API, reverse-proxy, SSE, and the
    // embedded council/health routes set (or intentionally omit) their own
    // headers — leave them alone so we never clobber `Content-Type:
    // text/event-stream` caching or proxied JSON.
    // `.wasm` is owned by the `wasm_headers` layer (it forces the MIME type
    // `instantiateStreaming` requires). Skip it here so we never overwrite
    // that Cache-Control.
    let is_dynamic = path.starts_with("/v1/")
        || path.starts_with("/api/")
        || path == "/health"
        || path.ends_with(".wasm");
    if is_dynamic {
        return next.run(req).await;
    }

    let mut resp = next.run(req).await;

    let value = if path == "/sw.js"
        || path == "/login"
        || path == "/logout"
        || path == "/"
        || path.ends_with('/')
        || path.ends_with(".html")
        || path.ends_with("manifest.webmanifest")
    {
        // Shell + worker + manifest: always revalidate, never pin.
        resp.headers_mut().insert(
            header::PRAGMA,
            axum::http::HeaderValue::from_static("no-cache"),
        );
        "no-cache, no-store, must-revalidate"
    } else if is_hashed_asset(&path) {
        // Content-addressed build artifacts: cache forever.
        "public, max-age=31536000, immutable"
    } else {
        // Icons and other un-hashed assets: brief cache, then revalidate.
        "public, max-age=300, must-revalidate"
    };

    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static(value),
    );
    resp
}

/// True for Trunk's content-hashed build artifacts. Trunk emits the hash as a
/// `-<hex>` suffix on the file stem, e.g.:
///   `index-1a2b3c4d5e.js`
///   `ocean-surface-ui-1a2b3c4d5e_bg.wasm`
///   `style-1a2b3c4d5e.css`
/// The hash is a hex run of 8+ chars at the end of the stem, so the same URL
/// always maps to the same bytes — safe to mark `immutable`. The HTML shell and
/// `sw.js` carry no hash and are handled by the no-store branch above.
fn is_hashed_asset(path: &str) -> bool {
    // Restrict to immutable asset extensions.
    let lower = path.to_ascii_lowercase();
    if !(lower.ends_with(".js") || lower.ends_with(".wasm") || lower.ends_with(".css")) {
        return false;
    }
    // Filename only, then strip the extension and the wasm-bindgen `_bg` infix
    // so the trailing `-<hash>` is exposed regardless of asset type.
    let file = path.rsplit('/').next().unwrap_or(path);
    let stem = match file.rsplit_once('.') {
        Some((stem, _ext)) => stem,
        None => return false,
    };
    let stem = stem.strip_suffix("_bg").unwrap_or(stem);
    // The stem must end in `-<8+ hex>`.
    match stem.rsplit_once('-') {
        Some((_, hash)) => hash.len() >= 8 && hash.chars().all(|c| c.is_ascii_hexdigit()),
        None => false,
    }
}

/// Health check. STT/TTS routes are always available — per-request errors
/// carry the daemon's credential state (the proxy no longer holds the xAI key).
///
/// `session_messages` and `room_messages` are the daemon's own: the web app sends a
/// message again only to an Ocean that takes it once. They are 0 for a daemon that does
/// not know the field, and null as long as no daemon answers.
async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
    let daemon = async {
        let url = format!("{}/health", state.daemon_url.trim_end_matches('/'));
        let answer = state.http_json.get(url).send().await.ok()?;
        let health = answer.error_for_status().ok()?.json::<Value>().await.ok()?;
        let health = health.as_object()?;
        let level = |of: &str| health.get(of).cloned().unwrap_or(json!(0));
        Some((level("session_messages"), level("room_messages")))
    };
    // Whoever looks after this proxy waits only two seconds.
    let levels = tokio::time::timeout(std::time::Duration::from_secs(1), daemon).await;
    let (session_messages, room_messages) = levels.ok().flatten().unzip();
    Json(json!({
        "ok": true,
        "service": "ocean-surface-proxy",
        "stt": true,
        "tts": true,
        "session_messages": session_messages,
        "room_messages": room_messages,
        "release_revision": std::env::var("OCEAN_SURFACE_RELEASE_REVISION").ok(),
        "proxy_sha256": std::env::var("OCEAN_SURFACE_RELEASE_PROXY_SHA256").ok(),
    }))
}

/// Zero-config bootstrap the UI fetches on load. `daemon_url` is empty so the
/// client talks to the daemon through THIS origin (the /v1/agent/* reverse
/// proxy below) — works identically on localhost and through the tunnel, with
/// no mixed-content or hardcoded host.
async fn config(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(config_payload(&state))
}

fn config_payload(state: &AppState) -> Value {
    json!({
        "daemon_url": "",
        "has_auth": state.has_auth(),
        "voice_profile": state.voice_profile,
        "maps_key": state.maps_key.clone().unwrap_or_default(),
        "maps_map_id": state.maps_map_id.clone(),
        "livekit_room_id": state.default_livekit_room_id,
        "livekit_token_path": livekit_token_daemon_path(&state.default_livekit_room_id),
        "tldraw_sync_uri": state.tldraw_sync_uri.clone().unwrap_or_default(),
        "surface": {
            "livekit_room_id": state.default_livekit_room_id,
            "livekit_token_path": livekit_token_daemon_path(&state.default_livekit_room_id),
            "tldraw_sync_uri": state.tldraw_sync_uri.clone().unwrap_or_default(),
        }
    })
}

/// Reverse-proxy POST /v1/agent/turns to the local daemon.
///
/// The operator key shows the daemon that a person waits for this turn, so it goes
/// ahead of jobs. It allows nothing else there, and a turn without it only waits
/// longer: an unreadable key does not stop it, and a daemon on another computer, where
/// this key proves nothing, does not get it.
async fn proxy_turns(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let operator_key = is_on_this_computer(&state.daemon_url)
        .then(|| owner_operator_key(&state).ok().flatten())
        .flatten();
    proxy_send_json_as(
        &state,
        reqwest::Method::POST,
        "/v1/agent/turns",
        body,
        operator_key,
    )
    .await
}

/// Reverse-proxy POST /v1/agent/sessions to the local daemon.
async fn proxy_sessions_post(State(state): State<Arc<AppState>>, body: Bytes) -> impl IntoResponse {
    let Some(url) = upstream_url(&state.daemon_url, "/v1/agent/sessions", None) else {
        return upstream_path_rewritten();
    };
    match state
        .http_json
        .post(url)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_vec())
        .send()
        .await
    {
        Ok(resp) => {
            let status = resp.status();
            let bytes = match read_daemon_body(resp).await {
                Ok(bytes) => bytes,
                Err(response) => return response,
            };
            (
                StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                [(header::CONTENT_TYPE, "application/json")],
                bytes,
            )
                .into_response()
        }
        Err(err) => (StatusCode::BAD_GATEWAY, daemon_unreachable_body(&err)).into_response(),
    }
}

/// Reverse-proxy GET /v1/agent/sessions to the local daemon.
///
/// An open sessions panel reads the whole list every two seconds. Each page
/// therefore carries a tag of its content: the browser sends the tag of the copy
/// it holds, and a page that did not change is answered without its body.
async fn proxy_sessions(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let (status, page) = match get_json(&state, "/v1/agent/sessions", req.uri().query()).await {
        Ok(answer) => answer,
        Err(response) => return response,
    };
    if status != StatusCode::OK {
        return json_response(status, page);
    }
    let tag = format!("\"{}\"", URL_SAFE_NO_PAD.encode(Sha256::digest(&page)));
    let keep = [
        (header::ETAG, tag.clone()),
        (header::CACHE_CONTROL, "private, no-cache".into()),
    ];
    let held = req.headers().get(header::IF_NONE_MATCH);
    // A CDN that compresses the page marks its tag as weak: `W/"…"`.
    let unchanged = held
        .and_then(|tags| tags.to_str().ok())
        .is_some_and(|tags| tags.contains(&tag));
    if unchanged {
        (StatusCode::NOT_MODIFIED, keep).into_response()
    } else {
        (keep, json_response(status, page)).into_response()
    }
}

/// Single-session detail passthrough. The chat app loads a session's transcript
/// via GET /v1/sessions/{id} (and the /v1/agent/sessions/{id} variant). Without
/// these the proxy 404'd that path → the app parsed an empty body → "EOF while
/// parsing a value" → blank chat history on session switch.
async fn proxy_session_detail(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    req: Request,
) -> impl IntoResponse {
    let Some(path) = daemon_path_with_segment("/v1/sessions/", &id, "") else {
        return invalid_path();
    };
    proxy_get_json(&state, &path, req.uri().query()).await
}

async fn proxy_agent_session_detail(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> impl IntoResponse {
    let Some(path) = daemon_path_with_segment("/v1/agent/sessions/", &id, "") else {
        return invalid_path();
    };
    proxy_get_json(&state, &path, None).await
}

/// JSON GET passthrough helper for small daemon endpoints. `query` is the
/// caller's raw query string, forwarded verbatim after the approved path.
async fn proxy_get_json(state: &AppState, path: &str, query: Option<&str>) -> Response {
    match get_json(state, path, query).await {
        Ok((status, body)) => json_response(status, body),
        Err(response) => response,
    }
}

/// The daemon's answer to a JSON GET, or what to tell the browser without one.
#[allow(clippy::result_large_err)]
async fn get_json(
    state: &AppState,
    path: &str,
    query: Option<&str>,
) -> Result<(StatusCode, Bytes), Response> {
    let url = upstream_url(&state.daemon_url, path, query).ok_or_else(upstream_path_rewritten)?;
    let resp =
        state.http_json.get(url).send().await.map_err(|err| {
            (StatusCode::BAD_GATEWAY, daemon_unreachable_body(&err)).into_response()
        })?;
    Ok((resp.status(), read_daemon_body(resp).await?))
}

fn json_response(status: StatusCode, body: Bytes) -> Response {
    (status, [(header::CONTENT_TYPE, "application/json")], body).into_response()
}

/// JSON POST passthrough helper for small daemon endpoints.
async fn proxy_post_json(state: &AppState, path: &str, body: Bytes) -> Response {
    proxy_send_json(state, reqwest::Method::POST, path, body).await
}

/// JSON body passthrough helper for small daemon endpoints (POST/PUT).
async fn proxy_send_json(
    state: &AppState,
    method: reqwest::Method,
    path: &str,
    body: Bytes,
) -> Response {
    proxy_send_json_as(state, method, path, body, None).await
}

/// [`proxy_send_json`], attaching the Room operator credential when the
/// caller resolved one.
async fn proxy_send_json_as(
    state: &AppState,
    method: reqwest::Method,
    path: &str,
    body: Bytes,
    operator_key: Option<String>,
) -> Response {
    // The URL that will actually be sent is checked BEFORE the operator key
    // (already resolved by the caller) is attached to anything: a path the
    // parser would rewrite never carries the credential upstream.
    let Some(url) = upstream_url(&state.daemon_url, path, None) else {
        return upstream_path_rewritten();
    };
    let mut request = state
        .http_json
        .request(method, url)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_vec());
    if let Some(key) = operator_key {
        request = request.header(OPERATOR_HEADER, key);
    }
    match request.send().await {
        Ok(resp) => {
            let status = resp.status();
            let bytes = match read_daemon_body(resp).await {
                Ok(bytes) => bytes,
                Err(response) => return response,
            };
            (
                StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                [(header::CONTENT_TYPE, "application/json")],
                bytes,
            )
                .into_response()
        }
        Err(err) => (StatusCode::BAD_GATEWAY, daemon_unreachable_body(&err)).into_response(),
    }
}

/// Reverse-proxy GET /v1/models (model picker catalogue).
async fn proxy_models(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    proxy_get_json(&state, "/v1/models", None).await
}

/// Reverse-proxy GET /v1/me (the daemon owner identity rooms author as).
async fn proxy_me_get(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    proxy_get_json(&state, "/v1/me", None).await
}

/// Reverse-proxy PUT /v1/me (rename the daemon owner).
async fn proxy_me_put(State(state): State<Arc<AppState>>, body: Bytes) -> impl IntoResponse {
    let operator_key = match owner_operator_key(&state) {
        Ok(key) => key,
        Err(unavailable) => return unavailable.into_response(),
    };
    proxy_send_json_as(&state, reqwest::Method::PUT, "/v1/me", body, operator_key).await
}

/// This daemon's coding-plan routes (web identity M3); the allowlist and
/// operator-key handling live in [`coding_plans`].
async fn proxy_coding_plans(State(state): State<Arc<AppState>>, req: Request) -> Response {
    coding_plans::forward(&state, req).await
}

/// Reverse-proxy GET /v1/agents (named agent identity picker, TASK-9/TASK-11).
async fn proxy_agents(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    proxy_get_json(&state, "/v1/agents", None).await
}

/// GET /v1/extensions with the fields that the panel shows and no others, such as
/// the folder a package came from. An answer without them is an older daemon's,
/// and gets the 404 of a daemon that has no list at all.
async fn proxy_extensions(State(state): State<Arc<AppState>>) -> Response {
    let (status, body) = match get_json(&state, "/v1/extensions", None).await {
        Ok(answer) => answer,
        Err(response) => return response,
    };
    if status != StatusCode::OK {
        return json_response(status, body);
    }
    match serde_json::from_slice::<extensions::ExtensionList>(&body) {
        Ok(list) => Json(list).into_response(),
        Err(_) => {
            let error = r#"{"ok":false,"error":"extension_listing_unsupported"}"#;
            json_response(StatusCode::NOT_FOUND, Bytes::from_static(error.as_bytes()))
        }
    }
}

/// Reverse-proxy GET /v1/agent/history/search?q=&limit= (transcript search).
/// Without it the search box fell through to ServeDir → 404 → empty result
/// list, indistinguishable from "no matches". The query is forwarded: a route
/// whose meaning lives in it (`?path=`, `?q=`, `?state=`) breaks silently
/// without it.
async fn proxy_history_search(State(state): State<Arc<AppState>>, req: Request) -> Response {
    proxy_get_json(&state, "/v1/agent/history/search", req.uri().query()).await
}

/// Reverse-proxy GET /v1/fs/file?path=<path> (single file read). Sibling of
/// `/v1/fs/dirs`, which was routed while this one was not — so the tree listed
/// but every file in it opened empty.
async fn proxy_fs_file(State(state): State<Arc<AppState>>, req: Request) -> Response {
    proxy_get_json(&state, "/v1/fs/file", req.uri().query()).await
}

/// Reverse-proxy the daemon's read-only GitHub projections
/// (`/v1/repo/github/{project_id}/...`). One handler for the whole family.
///
/// The GitHub deck rendered permanently blank on web without this — the
/// surface's `.ok()?` turned a ServeDir 404 into `None`, which the deck draws
/// as "no pull requests" rather than as an error.
///
/// The upstream path is REBUILT from the matched route template, never copied
/// from the request. Axum matches `%2e%2e` as an ordinary `{project_id}` or
/// `{sha}` capture, but the URL parser the forward goes through reads `%2e%2e`
/// as `..` and collapses it: forwarding the request's own path would let
/// `/v1/repo/github/%2e%2e/pulls` reach the daemon as `/v1/repo/pulls`, a
/// route this table never allowed. Dot segments are refused outright —
/// re-encoding cannot help, since `%2E` is `.` to that parser too — and every
/// other capture is re-encoded into its slot, so the forwarded path always has
/// exactly the shape of a template registered above.
async fn proxy_repo_github(
    State(state): State<Arc<AppState>>,
    matched: axum::extract::MatchedPath,
    Path(captures): Path<std::collections::HashMap<String, String>>,
    req: Request,
) -> Response {
    let Some(path) = rebuild_from_template(matched.as_str(), &captures) else {
        return invalid_path();
    };
    proxy_get_json(&state, &path, req.uri().query()).await
}

/// Fill a route template's `{name}` slots from DECODED captures, refusing any
/// capture [`has_dot_segment`] refuses (a dot segment or a backslash) and
/// percent-encoding the rest into exactly one segment. `None` means "do not
/// forward": a refused capture, or a slot with no capture to fill it.
fn rebuild_from_template(
    template: &str,
    captures: &std::collections::HashMap<String, String>,
) -> Option<String> {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let close = rest[open..].find('}')? + open;
        let value = captures.get(&rest[open + 1..close])?;
        if has_dot_segment(value) {
            return None;
        }
        out.push_str(&percent_encode_path_segment(value));
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// Reverse-proxy GET /v1/fs/dirs?path=<path> (filesystem directory listing).
/// Forwards the full query string so `?path=~/dev` reaches the daemon intact.
async fn proxy_fs_dirs(State(state): State<Arc<AppState>>, req: Request) -> impl IntoResponse {
    let Some(url) = upstream_url(&state.daemon_url, "/v1/fs/dirs", req.uri().query()) else {
        return upstream_path_rewritten();
    };
    match state.http_json.get(url).send().await {
        Ok(resp) => {
            let status = resp.status();
            let bytes = match read_daemon_body(resp).await {
                Ok(bytes) => bytes,
                Err(response) => return response,
            };
            (
                StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                [(header::CONTENT_TYPE, "application/json")],
                bytes,
            )
                .into_response()
        }
        Err(err) => (StatusCode::BAD_GATEWAY, daemon_unreachable_body(&err)).into_response(),
    }
}

/// Reverse-proxy GET /v1/model (current selection).
async fn proxy_model_get(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    proxy_get_json(&state, "/v1/model", None).await
}

/// Reverse-proxy POST /v1/model (hot-swap the model).
async fn proxy_model_set(State(state): State<Arc<AppState>>, body: Bytes) -> impl IntoResponse {
    proxy_post_json(&state, "/v1/model", body).await
}

/// Reverse-proxy GET /v1/projects (project list for the picker).
async fn proxy_projects_list(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    proxy_get_json(&state, "/v1/projects", None).await
}

/// Reverse-proxy POST /v1/projects (create a project).
async fn proxy_projects_create(
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> impl IntoResponse {
    proxy_post_json(&state, "/v1/projects", body).await
}

/// Reverse-proxy GET /v1/projects/{id} (project + its sessions).
async fn proxy_project_get(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let Some(path) = daemon_path_with_segment("/v1/projects/", &id, "") else {
        return invalid_path();
    };
    proxy_get_json(&state, &path, None).await
}

/// Reverse-proxy PATCH /v1/projects/{id} (update name/config).
async fn proxy_project_patch(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> impl IntoResponse {
    let Some(path) = daemon_path_with_segment("/v1/projects/", &id, "") else {
        return invalid_path();
    };
    proxy_method_json(&state, reqwest::Method::PATCH, &path, body).await
}

/// Reverse-proxy DELETE /v1/projects/{id}.
async fn proxy_project_delete(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let Some(path) = daemon_path_with_segment("/v1/projects/", &id, "") else {
        return invalid_path();
    };
    proxy_method_json(&state, reqwest::Method::DELETE, &path, Bytes::new()).await
}

/// Reverse-proxy POST /v1/component/event (component interaction → daemon).
async fn proxy_component_event(
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> impl IntoResponse {
    proxy_post_json(&state, "/v1/component/event", body).await
}

/// Reverse-proxy POST /v1/calls/place (outbound call → daemon).
async fn proxy_call_place(State(state): State<Arc<AppState>>, body: Bytes) -> impl IntoResponse {
    proxy_post_json(&state, CALL_PLACE_DAEMON_PATH, body).await
}
/// Reverse-proxy POST /v1/voice/realtime/client-secret (ephemeral OpenAI
/// Realtime token mint → daemon; the key never reaches the browser).
async fn proxy_realtime_client_secret(
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> impl IntoResponse {
    proxy_post_json(&state, "/v1/voice/realtime/client-secret", body).await
}

/// Reverse-proxy POST /v1/voice/realtime/session (SDP offer → daemon's
/// provider-ordered realtime route; the answer names codex-plan or openai-api).
async fn proxy_realtime_session(
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> impl IntoResponse {
    proxy_post_json(&state, "/v1/voice/realtime/session", body).await
}

/// Reverse-proxy POST /v1/agent/sessions/{id}/messages (voice-agent handoff
/// note appended to a chat session → daemon).
async fn proxy_session_message_append(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> impl IntoResponse {
    let Some(path) = daemon_path_with_segment("/v1/agent/sessions/", &id, "/messages") else {
        return invalid_path();
    };
    proxy_post_json(&state, &path, body).await
}

/// Reverse-proxy POST /v1/agent/sessions/{id}/steer (mid-turn steering). The
/// daemon's status passes through unchanged: the composer reads 202 as
/// "accepted" and anything else as "send it as the next turn instead".
async fn proxy_session_steer(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let Some(path) = daemon_path_with_segment("/v1/agent/sessions/", &id, "/steer") else {
        return invalid_path();
    };
    proxy_post_json(&state, &path, body).await
}

/// Reverse-proxy GET /v1/agent/sessions/{id}/config (the model of a chat).
async fn proxy_session_config(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let Some(path) = daemon_path_with_segment("/v1/agent/sessions/", &id, "/config") else {
        return invalid_path();
    };
    proxy_get_json(&state, &path, None).await
}

/// Reverse-proxy PATCH /v1/agent/sessions/{id}/config.
async fn proxy_session_config_change(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> impl IntoResponse {
    let Some(path) = daemon_path_with_segment("/v1/agent/sessions/", &id, "/config") else {
        return invalid_path();
    };
    proxy_method_json(&state, reqwest::Method::PATCH, &path, body).await
}

/// Reverse-proxy POST /v1/rooms/{room_id}/livekit-token.
async fn proxy_livekit_token(
    State(state): State<Arc<AppState>>,
    Path(room_id): Path<String>,
    body: Bytes,
) -> impl IntoResponse {
    if has_dot_segment(&room_id) {
        return invalid_path();
    }
    proxy_post_json(&state, &livekit_token_daemon_path(&room_id), body).await
}

/// JSON passthrough for an arbitrary method (PATCH/DELETE), mirroring
/// proxy_post_json but with the verb supplied.
async fn proxy_method_json(
    state: &AppState,
    method: reqwest::Method,
    path: &str,
    body: Bytes,
) -> Response {
    let Some(url) = upstream_url(&state.daemon_url, path, None) else {
        return upstream_path_rewritten();
    };
    match state
        .http_json
        .request(method, url)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_vec())
        .send()
        .await
    {
        Ok(resp) => {
            let status = resp.status();
            let bytes = match read_daemon_body(resp).await {
                Ok(bytes) => bytes,
                Err(response) => return response,
            };
            (
                StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                [(header::CONTENT_TYPE, "application/json")],
                bytes,
            )
                .into_response()
        }
        Err(err) => (StatusCode::BAD_GATEWAY, daemon_unreachable_body(&err)).into_response(),
    }
}

/// Reverse-proxy GET /v1/requests (daemon-owned request-status snapshot).
async fn proxy_requests(State(state): State<Arc<AppState>>, req: Request) -> impl IntoResponse {
    proxy_get_json(&state, "/v1/requests", req.uri().query()).await
}

/// Reverse-proxy GET /v1/running: what runs or waits, with the helpers of each chat.
async fn proxy_running(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    proxy_get_json(&state, "/v1/running", None).await
}

/// Reverse-proxy GET /v1/sessions/{id}/changes.
async fn proxy_session_changes(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let Some(path) = daemon_path_with_segment("/v1/sessions/", &id, "/changes") else {
        return invalid_path();
    };
    proxy_get_json(&state, &path, None).await
}

/// Reverse-proxy POST /v1/sessions/{id}/undo: a plan, or carrying out the plan whose
/// digest the body has.
async fn proxy_session_undo(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> impl IntoResponse {
    let Some(path) = daemon_path_with_segment("/v1/sessions/", &id, "/undo") else {
        return invalid_path();
    };
    proxy_post_json(&state, &path, body).await
}

/// Reverse-proxy GET /v1/status: what is wrong with Ocean itself.
async fn proxy_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    proxy_get_json(&state, "/v1/status", None).await
}

/// Reverse-proxy GET /v1/jobs: the commands that go on in the background.
async fn proxy_jobs(State(state): State<Arc<AppState>>, req: Request) -> impl IntoResponse {
    proxy_get_json(&state, "/v1/jobs", req.uri().query()).await
}

/// Reverse-proxy POST /v1/jobs/{n}/stop.
async fn proxy_job_stop(
    State(state): State<Arc<AppState>>,
    Path(number): Path<i64>,
) -> impl IntoResponse {
    proxy_post_json(&state, &format!("/v1/jobs/{number}/stop"), Bytes::new()).await
}

/// Stream the daemon browser screencast through the authenticated PWA origin.
async fn proxy_browser_screencast(State(state): State<Arc<AppState>>, _req: Request) -> Response {
    let Some(url) = upstream_url(&state.daemon_url, "/v1/browser/screencast", None) else {
        return upstream_path_rewritten();
    };
    match state.http.get(url).send().await {
        Ok(resp) => sse_stream_response(resp),
        Err(err) => (StatusCode::BAD_GATEWAY, daemon_unreachable_body(&err)).into_response(),
    }
}

/// Forward one browser input event through the authenticated PWA origin.
async fn proxy_browser_input(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    proxy_post_json(&state, "/v1/browser/input", body).await
}

/// Reverse-proxy GET /v1/browser/boxes (live browser-pool boxes).
async fn proxy_browser_boxes(State(state): State<Arc<AppState>>) -> Response {
    proxy_get_json(&state, "/v1/browser/boxes", None).await
}

/// The only body a takeover may carry: the refresh-only heartbeat, which the
/// daemon refuses with 409 instead of starting a new takeover.
const TAKEOVER_REFRESH_BODY: &[u8] = br#"{"refresh":true}"#;

/// Reverse-proxy POST (take over, or refresh with `{"refresh":true}`) /
/// DELETE (hand back) /v1/browser/boxes/{session_id}/takeover. Pausing an
/// agent and driving its computer is operator authority: like the owner
/// mutations, the proxy attaches the daemon's operator key for its logged-in
/// session (nothing with login off, so the daemon keeps refusing). The path
/// and body are checked before the key is read. The body is not relayed: an
/// empty body or `{}` forwards empty, the refresh object (POST only) forwards
/// as the fixed bytes, anything else is refused.
async fn proxy_browser_takeover(
    State(state): State<Arc<AppState>>,
    method: axum::http::Method,
    Path(session_id): Path<String>,
    body: Bytes,
) -> Response {
    let Some(path) = daemon_path_with_segment("/v1/browser/boxes/", &session_id, "/takeover")
    else {
        return invalid_path();
    };
    let is_delete = method == axum::http::Method::DELETE;
    let parsed = serde_json::from_slice::<Value>(&body).ok();
    let forwarded = if body.iter().all(u8::is_ascii_whitespace) || parsed == Some(json!({})) {
        Bytes::new()
    } else if !is_delete && parsed == Some(json!({ "refresh": true })) {
        Bytes::from_static(TAKEOVER_REFRESH_BODY)
    } else {
        return (StatusCode::BAD_REQUEST, "invalid takeover body").into_response();
    };
    let method = if is_delete {
        reqwest::Method::DELETE
    } else {
        reqwest::Method::POST
    };
    let operator_key = match owner_operator_key(&state) {
        Ok(key) => key,
        Err(unavailable) => return unavailable.into_response(),
    };
    proxy_send_json_as(&state, method, &path, forwarded, operator_key).await
}

/// Reverse-proxy POST /v1/requests/{id}/cancel (halt a running turn).
async fn proxy_cancel(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let Some(path) = daemon_path_with_segment("/v1/requests/", &id, "/cancel") else {
        return invalid_path();
    };
    proxy_post_json(&state, &path, Bytes::new()).await
}

/// Reverse-proxy POST /v1/requests/{id}/start (let a turn that waits for a provider
/// go on now).
async fn proxy_start(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> impl IntoResponse {
    let Some(path) = daemon_path_with_segment("/v1/requests/", &id, "/start") else {
        return invalid_path();
    };
    proxy_post_json(&state, &path, body).await
}

fn livekit_token_daemon_path(room_id: &str) -> String {
    format!(
        "/v1/rooms/{}/livekit-token",
        percent_encode_path_segment(room_id)
    )
}

/// CSP violation sink (TASK-74).
///
/// The report-only policy shipped in TASK-72 had nowhere to report, which made
/// it decorative: browsers logged violations to their own consoles and no
/// operator ever saw them. Enforcing `script-src` safely requires knowing what
/// a real policy would actually break — measure first, enforce second.
///
/// Deliberately minimal and defensive, because this endpoint is reachable by
/// anything that can reach the proxy:
/// - the body is capped and never parsed as trusted structure; we log the
///   fields we care about and drop the rest,
/// - it always answers 204 so a browser never retries or surfaces an error to
///   the operator,
/// - it logs at `info` (not `warn`) since violations are expected during the
///   measurement phase and should not read as incidents.
async fn csp_report(body: Bytes) -> impl IntoResponse {
    // A violation report is small; anything larger is not a browser.
    const MAX: usize = 16 * 1024;
    if body.len() > MAX {
        return StatusCode::NO_CONTENT;
    }
    match serde_json::from_slice::<Value>(&body) {
        Ok(report) => {
            // Both the legacy `csp-report` envelope and the newer flat shape.
            let r = report.get("csp-report").unwrap_or(&report);
            tracing::info!(
                directive = %r.get("effective-directive")
                    .or_else(|| r.get("violated-directive"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("?"),
                blocked = %r.get("blocked-uri").and_then(|v| v.as_str()).unwrap_or("?"),
                document = %r.get("document-uri").and_then(|v| v.as_str()).unwrap_or("?"),
                "csp violation (report-only)"
            );
        }
        Err(_) => {
            tracing::info!(bytes = body.len(), "csp violation report: unparseable body");
        }
    }
    StatusCode::NO_CONTENT
}

/// Opaque 502 body for an unreachable daemon (TASK-73).
///
/// A `reqwest::Error`'s `Display` includes the full upstream URL, so the old
/// `format!("daemon unreachable: {err}")` handed every caller the daemon's
/// bind address, port, and internal path shape. That is behind auth, but an
/// auth boundary should not narrate its own topology. The detail goes to the
/// log — where operators can actually use it — and the client gets a fixed
/// string.
fn daemon_unreachable_body(err: &reqwest::Error) -> &'static str {
    tracing::warn!(error = %err, "daemon unreachable");
    "daemon unreachable"
}

/// Buffer a daemon reply completely before forwarding its status and headers.
/// A truncated or timed-out body is an upstream failure, never empty success.
#[allow(clippy::result_large_err)]
async fn read_daemon_body(resp: reqwest::Response) -> Result<Bytes, Response> {
    resp.bytes()
        .await
        .map_err(|err| (StatusCode::BAD_GATEWAY, daemon_unreachable_body(&err)).into_response())
}

/// Timeout for buffered JSON forwards (TASK-73). Generous enough that a slow
/// but working daemon still answers — a cold model call can take a while —
/// while bounding the case the audit found: a WEDGED daemon previously hung
/// every JSON passthrough forever, because they all shared the untimed client
/// that SSE legitimately requires.
const JSON_FORWARD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Length-independent byte comparison (TASK-73).
///
/// Returns false for a length mismatch, but reads BOTH inputs fully before
/// answering so the work done is a function of the inputs' sizes rather than
/// of how many leading bytes happened to match. This is deliberately a small
/// local helper rather than a new dependency: the proxy has one credential
/// comparison, and adding a crypto crate to a boundary binary for six lines
/// is a worse trade than the six lines.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        // Still touch both, so a length probe is not obviously cheaper.
        let mut sink = 0u8;
        for byte in a.iter().chain(b.iter()) {
            sink |= *byte;
        }
        return std::hint::black_box(sink) == 0 && false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// True when a client-supplied path tail contains a dot segment (`.` or `..`).
///
/// The wildcard forwarders build their upstream URL by string-formatting a
/// client-controlled tail into it. `reqwest`'s `Url::parse` then applies RFC
/// 3986 dot-segment removal, so a tail carrying `..` COLLAPSES the traversal
/// and reaches a daemon path the proxy's route table never exposed (TASK-71,
/// probe-confirmed: `/v1/rooms/persistent/../../../v1/agent/turns` arrived at
/// the daemon as `/v1/agent/turns`). That matters more here than in a normal
/// reverse proxy: the daemon behind this boundary has NO auth of its own and
/// runs with tool execution ungated, so the proxy's route table is the real
/// allow-list of internet-reachable surface. A traversal makes it advisory.
///
/// TASK-82: this guard DECODES each segment itself rather than trusting the
/// caller to hand it a decoded value.
///
/// The original version documented "call this on the DECODED tail" and one of
/// its two call sites then passed the raw request path. `%2e%2e` is not
/// literally `..`, so it sailed through the guard — and the `url` crate
/// percent-decodes BEFORE applying RFC 3986 dot-segment removal, so the
/// traversal collapsed upstream anyway. Confirmed live: raw `..` returned 400
/// while `%2e%2e` reached the daemon with 200.
///
/// A rule that depends on every caller passing the right form is a rule that
/// eventually meets a caller who doesn't. Decoding here makes the guard
/// correct on BOTH raw and encoded input, so neither call site can hold it
/// wrong.
///
/// Percent-decoding is done per segment and is deliberately tolerant of
/// malformed escapes (a stray `%` is kept literally) — this is a security
/// check, not a parser, and anything it cannot decode it must not silently
/// treat as safe. Double-encoded input (`%252e`) decodes to the literal text
/// `%2e`, which is not a dot segment and is also not what the upstream `url`
/// crate will collapse (it decodes once), so single-pass decoding matches
/// upstream behavior exactly.
///
/// Segments are split on `/` so a legitimate id containing dots (`room.v2`)
/// is unaffected; only a segment that IS `.` or `..` after decoding is refused.
///
/// A backslash is refused too, raw or as `%5C` in either case. The WHATWG
/// parser `reqwest` uses treats `\` as `/` for http(s) URLs, so splitting the
/// client's path on `/` alone judged `team\..\..\..\agent\turns` to be ONE
/// harmless segment while the parser saw several and collapsed the dots —
/// hyper accepts a raw `\` in the request target, so that is how an
/// unproxied daemon route (and, on the owner-mutation shapes, the operator
/// key) could be reached. `%5C` is not rewritten by the parser, but no daemon
/// route has a legitimate use for a backslash and refusing it at the same
/// gate keeps the rule one sentence long. [`upstream_url`] is the second,
/// independent half: it refuses whatever the parser would rewrite, whether
/// or not this list knows the shape.
fn has_dot_segment(path: &str) -> bool {
    path.split('/').any(|seg| {
        let decoded = decode_segment(seg);
        matches!(decoded.as_str(), "." | "..") || decoded.contains('\\')
    })
}

/// The refusal [`upstream_url`] answers with. A fixed code, never an echo of
/// the path — the path is attacker-shaped and the reply may be rendered.
fn upstream_path_rewritten() -> Response {
    (
        StatusCode::BAD_REQUEST,
        [(header::CONTENT_TYPE, "application/json")],
        Bytes::from_static(br#"{"ok":false,"error":"upstream_path_rewritten"}"#),
    )
        .into_response()
}

/// Build the URL a forward will actually send, and refuse it unless the
/// parsed URL still addresses exactly the path the proxy decided to forward.
///
/// Every guard before this one reasons about a STRING; this one reasons about
/// what will go on the wire. The `url` crate normalises on parse — dot
/// segments collapse, `\` becomes `/`, tabs and newlines vanish — and each of
/// those is a way for a path the proxy approved (or attached the operator key
/// to) to arrive upstream as a different route. Comparing the parsed path to
/// the intended one makes the whole normalisation class inert, including
/// rules a future dependency bump adds. Same shape as the Tauri shell's
/// `daemon_transport` path check.
///
/// The returned [`reqwest::Url`] is what callers hand to the client, so the
/// value checked is the value sent — a `&str` would be parsed a second time.
/// `None` is answered with [`upstream_path_rewritten`]. The query is appended
/// verbatim; it cannot move the path.
fn upstream_url(daemon_url: &str, path: &str, query: Option<&str>) -> Option<reqwest::Url> {
    let base = daemon_url.trim_end_matches('/');
    let base_url = reqwest::Url::parse(base).ok()?;
    let intended = format!("{}{path}", base_url.path().trim_end_matches('/'));
    let raw = match query {
        Some(query) => format!("{base}{path}?{query}"),
        None => format!("{base}{path}"),
    };
    reqwest::Url::parse(&raw)
        .ok()
        .filter(|url| url.path() == intended)
}

/// A daemon path carrying one client-supplied segment, or `None` when the
/// segment would reach a route the proxy never exposed.
///
/// `segment` is an axum `Path` capture, so it has ALREADY been percent-decoded
/// once: `%2F` arrives as `/` and `%3F` as `?`. Formatting it raw — as the
/// sessions/projects/permissions/cancel forwarders used to — let a single
/// captured segment become several upstream segments (or a query). Encoding
/// puts it back into exactly one segment; the dot guard catches `..`, which
/// the encoder leaves alone because `.` is unreserved.
fn daemon_path_with_segment(prefix: &str, segment: &str, suffix: &str) -> Option<String> {
    if has_dot_segment(segment) {
        return None;
    }
    Some(format!(
        "{prefix}{}{suffix}",
        percent_encode_path_segment(segment)
    ))
}

/// The dot guard's answer: plain text, fixed, never an echo of the path.
fn invalid_path() -> Response {
    (StatusCode::BAD_REQUEST, "invalid path").into_response()
}

/// Single-pass percent-decode of one path segment, for [`has_dot_segment`].
/// Invalid escapes are preserved literally rather than dropped, so a
/// malformed input can never decode into something shorter that looks safe.
fn decode_segment(seg: &str) -> String {
    let bytes = seg.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn percent_encode_path_segment(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(byte as char);
            }
            _ => {
                use std::fmt::Write as _;
                write!(encoded, "%{byte:02X}").expect("writing to string should not fail");
            }
        }
    }
    encoded
}

/// Reverse-proxy the daemon's `/v1/longhouse/*` control endpoints (e.g.
/// `demo`, `convene`). Forwards method, path tail, query, and body so the
/// deck can drive a council through this same origin. The resulting council
/// events arrive on the existing `/v1/agent/events` SSE stream.
async fn proxy_longhouse(State(state): State<Arc<AppState>>, req: Request) -> impl IntoResponse {
    // Forward the RAW request path, not the `{*rest}` capture. The capture is
    // percent-DECODED, so `%3F` in it became a `?` that started a query and
    // `%2F` became a segment boundary the client never sent. The raw path is
    // still under `/v1/longhouse/` — that is the only route wired here.
    // TASK-71: refuse dot segments (and backslashes) before they can collapse
    // into a daemon path this route was never meant to reach; the guard
    // decodes each segment itself, so `%2e%2e` is caught on the raw form too.
    let path = req.uri().path().to_string();
    if has_dot_segment(&path) {
        return invalid_path();
    }
    let method = req.method().clone();
    let Some(url) = upstream_url(&state.daemon_url, &path, req.uri().query()) else {
        return upstream_path_rewritten();
    };
    // buffer the (small) body so we can forward it on POST
    // TASK-73: a body over the cap previously became an EMPTY forwarded
    // request via unwrap_or_default() — a truncation that presents upstream as
    // a legitimate call. Refuse it instead.
    let body = match axum::body::to_bytes(req.into_body(), 1 << 20).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return (StatusCode::PAYLOAD_TOO_LARGE, "request body too large").into_response();
        }
    };
    let builder = if method == axum::http::Method::POST {
        state
            .http_json
            .post(url)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_vec())
    } else {
        state.http_json.get(url)
    };
    match builder.send().await {
        Ok(resp) => {
            let status = resp.status();
            let bytes = match read_daemon_body(resp).await {
                Ok(bytes) => bytes,
                Err(response) => return response,
            };
            (
                StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                [(header::CONTENT_TYPE, "application/json")],
                bytes,
            )
                .into_response()
        }
        Err(err) => (StatusCode::BAD_GATEWAY, daemon_unreachable_body(&err)).into_response(),
    }
}

/// Reverse-proxy the daemon's persistent-rooms API (`/v1/rooms/persistent`
/// and everything under it). Mirrors `proxy_longhouse` — forwards the method,
/// full path, query string, and body — but also handles DELETE (leave a room:
/// `DELETE /v1/rooms/persistent/{key}/participants/{id}`). One handler serves
/// the whole subtree: list (GET) + create (POST) on the bare path, plus room
/// get (GET), join (POST), leave (DELETE), post-message (POST), transcript
/// (GET, `?after_seq=`), and the live event tail (GET, exact `{key}/events`
/// shape — streamed via sse_stream_response with Last-Event-ID resume).
///
/// [`RoomsPersistentShape`] splits out the three lanes that are not
/// JSON-in / JSON-out: the SSE tail, the raw-bytes attachment upload, and the
/// attachment download whose upstream headers must survive verbatim.
async fn proxy_rooms_persistent(
    State(state): State<Arc<AppState>>,
    req: Request,
) -> impl IntoResponse {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    // TASK-71: this handler forwards the RAW request path verbatim, so a `..`
    // segment would collapse upstream into an unproxied daemon route. Refuse
    // before the SSE branch below, so both the streaming and buffered paths
    // are covered by one check. Backslashes are refused here too: the parser
    // reads `\` as `/`, which is how `team\..\..\..\agent\turns` once reached
    // `/v1/agent/turns` through this handler.
    if has_dot_segment(&path) {
        return invalid_path();
    }
    // The URL that will actually be sent, checked BEFORE the operator key is
    // read below: a path the parser would rewrite never reaches the key.
    let Some(url) = upstream_url(&state.daemon_url, &path, req.uri().query()) else {
        return upstream_path_rewritten();
    };

    // TASK-11: GET paths that match the exact shape
    // `/v1/rooms/persistent/{key}/events` (exactly one key segment before
    // `/events`) must stream through sse_stream_response rather than buffering
    // (axum rejects a separate {key}/events route alongside {*rest}).
    // Reconstructed from path segments to avoid a loose ends_with; the two
    // attachment lanes are classified the same way.
    let shape = rooms_persistent_shape(&method, &path);
    if shape == RoomsPersistentShape::EventsTail {
        let mut upstream = state.http.get(url);
        if let Some(last_id) = req.headers().get("last-event-id") {
            if let Ok(val) = last_id.to_str() {
                upstream = upstream.header("Last-Event-ID", val);
            }
        }
        return match upstream.send().await {
            Ok(resp) => sse_stream_response(resp),
            Err(err) => (StatusCode::BAD_GATEWAY, daemon_unreachable_body(&err)).into_response(),
        };
    }

    // The path is always under /v1/rooms/persistent, /v1/rooms/inbox or an
    // agent's renewal (the only routes wired to this handler); it is forwarded unchanged, with
    // the query string preserved so the transcript tail's ?after_seq= and an
    // attachment upload's metadata reach the daemon.
    // An attachment upload declares its own type; every other forward in this
    // subtree is JSON. Read it BEFORE the body consumes the request.
    let declared_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    // buffer the body so we can forward it on POST/PATCH/PUT/DELETE
    // TASK-73: a body over the cap previously became an EMPTY forwarded
    // request via unwrap_or_default() — a truncation that presents upstream as
    // a legitimate call. Refuse it instead.
    //
    // The 1 MiB ceiling is right for JSON and WRONG for an attachment: it made
    // the daemon's 8 MiB cap unreachable from a browser, so every upload over
    // 1 MiB died here with an untyped 413 that no client could explain.
    let body_limit = match shape {
        RoomsPersistentShape::AttachmentUpload => ATTACHMENT_UPLOAD_BODY_LIMIT,
        _ => ROOMS_JSON_BODY_LIMIT,
    };
    let body = match axum::body::to_bytes(req.into_body(), body_limit).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return (StatusCode::PAYLOAD_TOO_LARGE, "request body too large").into_response();
        }
    };
    let operator_key = if is_owner_mutation(&method, &path) {
        match owner_operator_key(&state) {
            Ok(key) => key,
            Err(unavailable) => return unavailable.into_response(),
        }
    } else {
        None
    };
    let builder = if method == axum::http::Method::GET {
        state.http_json.get(url)
    } else {
        // Raw attachment bytes are not JSON, and saying they are is a lie any
        // middlebox between here and the daemon is entitled to act on. The
        // daemon reads the body as bytes and ignores this header either way.
        let forwarded_type = match shape {
            RoomsPersistentShape::AttachmentUpload => declared_type
                .as_deref()
                .unwrap_or("application/octet-stream"),
            _ => "application/json",
        };
        state
            .http_json
            .request(method, url)
            .header(header::CONTENT_TYPE, forwarded_type)
            .body(body.to_vec())
    };
    let builder = match operator_key {
        Some(key) => builder.header(OPERATOR_HEADER, key),
        None => builder,
    };
    match builder.send().await {
        Ok(resp) => {
            let status =
                StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            if shape == RoomsPersistentShape::AttachmentDownload {
                return attachment_download_response(status, resp).await;
            }
            let bytes = match read_daemon_body(resp).await {
                Ok(bytes) => bytes,
                Err(response) => return response,
            };
            (status, [(header::CONTENT_TYPE, "application/json")], bytes).into_response()
        }
        Err(err) => (StatusCode::BAD_GATEWAY, daemon_unreachable_body(&err)).into_response(),
    }
}

/// Build a streaming SSE response from an upstream reqwest `Response`, forwarding
/// the status + the upstream `text/event-stream` body **immediately** (header
/// flush happens as soon as this response is returned — before any body byte) and
/// stamping the explicit no-buffer hints so the proxy AND Cloudflare flush the
/// stream at t=0 instead of buffering it.
///
/// The buffer point that broke the deployed app was NOT the proxy (it already
/// streams via `bytes_stream()` → `Body::from_stream`, which forwards chunks as
/// they arrive). It was the CDN: Cloudflare buffered the `text/event-stream`
/// response ~15s before flushing headers, so the browser's `EventSource` sat in
/// CONNECTING and chat replies never arrived. The cure is the explicit signals
/// every nginx/CDN honors:
///   - `X-Accel-Buffering: no`  → "do not buffer this stream, flush now"
///   - `Cache-Control: no-cache, no-transform` → don't cache, don't buffer-to-
///     compress (no-transform stops Cloudflare from holding the stream to gzip it)
fn sse_stream_response(resp: reqwest::Response) -> Response {
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::OK);
    let upstream_headers = resp.headers().clone();
    let mut headers = sse_no_buffer_headers();
    for name in [
        header::PRAGMA,
        header::EXPIRES,
        HeaderName::from_static("x-observatory-cursor"),
        HeaderName::from_static("x-observatory-instance"),
    ] {
        if let Some(value) = upstream_headers.get(&name) {
            headers.insert(name, value.clone());
        }
    }
    // Pipe the upstream byte stream into the response body unchanged so deltas
    // arrive in real time.
    let stream = resp.bytes_stream();
    let body = axum::body::Body::from_stream(stream);
    (status, headers, body).into_response()
}

/// The header set that makes an SSE response flush immediately end-to-end:
///   - `Content-Type: text/event-stream` — the stream content type Cloudflare
///     auto-recognizes and (usually) won't buffer.
///   - `Cache-Control: no-cache, no-transform` — don't cache; `no-transform`
///     stops Cloudflare from holding the stream to gzip it.
///   - `X-Accel-Buffering: no` — the canonical "do not buffer this stream" hint
///     nginx and Cloudflare honor, which forces the headers to flush at t=0.
fn sse_no_buffer_headers() -> axum::http::HeaderMap {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-cache, no-transform"),
    );
    headers.insert(
        HeaderName::from_static("x-accel-buffering"),
        axum::http::HeaderValue::from_static("no"),
    );
    headers
}

/// Reverse-proxy one of the daemon's event streams at the path of the request: the
/// control stream `GET /v1/events` (OCEAN-135), whose permission cards every gated turn
/// waits for, and `GET /v1/rooms/changes`, which keeps the room list right. Mirrors
/// `proxy_events`: the upstream body goes straight through, and the whole query string
/// (e.g. `?session_id=`) goes to the daemon.
async fn proxy_event_stream(State(state): State<Arc<AppState>>, req: Request) -> impl IntoResponse {
    let uri = req.uri();
    let Some(url) = upstream_url(&state.daemon_url, uri.path(), uri.query()) else {
        return upstream_path_rewritten();
    };
    match state.http.get(url).send().await {
        Ok(resp) => sse_stream_response(resp),
        Err(err) => (StatusCode::BAD_GATEWAY, daemon_unreachable_body(&err)).into_response(),
    }
}

/// Reverse-proxy GET /v1/permissions (permission snapshot). The web UI polls
/// this to render pending-permission cards; without it the request fell through
/// to ServeDir → 404 (empty body) → "permission snapshot rejected".
async fn proxy_permissions_snapshot(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    proxy_get_json(&state, "/v1/permissions", None).await
}

/// Reverse-proxy POST /v1/permissions/{id}/decision (OCEAN-136). The web UI
/// answers a permission prompt here (Allow/Deny); the body matches the
/// daemon's decision payload. Forwards the {id} + body so the decision reaches
/// the daemon — without it Allow/Deny 404'd and the gated turn stayed stuck.
async fn proxy_permission_decision(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> impl IntoResponse {
    let Some(path) = daemon_path_with_segment("/v1/permissions/", &id, "/decision") else {
        return invalid_path();
    };
    proxy_post_json(&state, &path, body).await
}

/// Reverse-proxy the daemon's SSE event stream. We stream the upstream body
/// straight through so deltas arrive in real time.
async fn proxy_events(State(state): State<Arc<AppState>>, req: Request) -> impl IntoResponse {
    // Preserve ?session_id= query string — scopes SSE to one session per
    // OCEAN_ECOSYSTEM_CONTRACT.md. Do not strip. The full upstream query is
    // forwarded verbatim so session_id (and any other params like ?all=1)
    // reaches the daemon and the stream stays scoped to the caller's session.
    let Some(url) = upstream_url(&state.daemon_url, "/v1/agent/events", req.uri().query()) else {
        return upstream_path_rewritten();
    };
    let mut upstream = state.http.get(url);
    if let Some(last_event_id) = req.headers().get("last-event-id") {
        if let Ok(last_event_id) = last_event_id.to_str() {
            upstream = upstream.header("Last-Event-ID", last_event_id);
        }
    }
    match upstream.send().await {
        Ok(resp) => sse_stream_response(resp),
        Err(err) => (StatusCode::BAD_GATEWAY, daemon_unreachable_body(&err)).into_response(),
    }
}

/// Reverse-proxy all read-only Observatory routes with the current daemon-minted
/// credential. Snapshot/replay are buffered JSON; events remains an unbuffered
/// SSE byte stream with Last-Event-ID resume preserved end to end.
async fn proxy_observatory(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let token = match read_observer_token(&state.observer_token_path) {
        Ok(token) => token,
        Err(error) => {
            tracing::warn!(%error, path = %state.observer_token_path.display(), "observatory credential unavailable");
            // TASK-73: the error stringifies io::Error, which carries the FULL
            // filesystem path of the credential file. Log it, never ship it.
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "observatory credential unavailable",
            )
                .into_response();
        }
    };
    let path = req.uri().path();
    let Some(url) = upstream_url(&state.daemon_url, path, req.uri().query()) else {
        return upstream_path_rewritten();
    };
    // TASK-83: this one handler serves BOTH an SSE tail (`/events`) and
    // buffered routes (`/snapshot`, `/replay`), so the client must be chosen
    // by route shape rather than swapped wholesale. The streaming tail keeps
    // the untimed client — a timeout there would sever a live session — while
    // the buffered routes get the bounded one, which is what TASK-73 intended
    // and missed here because the choice happens before the branch below.
    let is_stream = path.ends_with("/events");
    let client = if is_stream {
        &state.http
    } else {
        &state.http_json
    };
    let mut upstream = client.get(url).bearer_auth(token);
    if let Some(last_event_id) = req.headers().get("last-event-id") {
        if let Ok(last_event_id) = last_event_id.to_str() {
            upstream = upstream.header("Last-Event-ID", last_event_id);
        }
    }

    let response = match upstream.send().await {
        Ok(response) => response,
        Err(error) => {
            return (StatusCode::BAD_GATEWAY, daemon_unreachable_body(&error)).into_response();
        }
    };
    if is_stream {
        return sse_stream_response(response);
    }

    let status =
        StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let upstream_headers = response.headers().clone();
    let body = match read_daemon_body(response).await {
        Ok(body) => body,
        Err(response) => return response,
    };
    let mut response = (status, body).into_response();
    for name in [
        header::CONTENT_TYPE,
        header::CACHE_CONTROL,
        header::PRAGMA,
        header::EXPIRES,
        HeaderName::from_static("x-observatory-cursor"),
        HeaderName::from_static("x-observatory-instance"),
    ] {
        if let Some(value) = upstream_headers.get(&name) {
            response.headers_mut().insert(name, value.clone());
        }
    }
    response
}

/// POST /api/stt — forward raw audio bytes to the daemon's voice STT endpoint.
/// The daemon holds the xAI key and handles multipart construction.
/// Returns `{ok, text}` on success, `{ok: false, error}` on failure.
async fn stt(State(state): State<Arc<AppState>>, body: Bytes) -> impl IntoResponse {
    let Some(url) = upstream_url(&state.daemon_url, "/v1/voice/stt", None) else {
        return upstream_path_rewritten();
    };

    // TASK-83: buffered (the response is read to completion via `.json()`),
    // so it belongs on the timed client. It was left on the untimed SSE
    // client when TASK-73 split them, so a wedged daemon hung dictation
    // forever instead of failing.
    let resp = match state
        .http_json
        .post(url)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(body.to_vec())
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(err) => {
            tracing::error!(error = %err, "stt daemon unreachable");
            return Json(json!({ "ok": false, "error": "stt daemon unreachable" })).into_response();
        }
    };

    let status = resp.status();

    // Tolerate non-JSON bodies from the daemon (a 502 gateway error etc).
    let payload: Value = match resp.json().await {
        Ok(v) => v,
        Err(_) => {
            return Json(json!({ "ok": false, "error": "stt daemon returned invalid JSON" }))
                .into_response();
        }
    };

    translate_stt_daemon_response(status, &payload)
}

/// Translate a daemon STT response into the browser-facing `{ok, text}` or
/// `{ok: false, error}` JSON shape.
fn translate_stt_daemon_response(status: StatusCode, payload: &Value) -> Response {
    if status.is_success() {
        let text = payload
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        Json(json!({ "ok": true, "text": text })).into_response()
    } else {
        let error = payload
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("stt_failed");
        tracing::error!(%status, ?payload, "stt daemon error");
        Json(json!({ "ok": false, "error": error })).into_response()
    }
}

#[derive(Deserialize)]
struct TtsRequest {
    text: String,
}

/// POST /api/tts — forward `{text}` to the daemon's voice TTS endpoint.
/// The daemon holds the xAI key and handles upstream construction.
/// Forwards `voice` from the configured profile so the daemon applies it.
async fn tts(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TtsRequest>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let text = req.text.trim().to_string();
    if text.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "text required".to_string()));
    }

    let url = upstream_url(&state.daemon_url, "/v1/voice/tts", None).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "upstream_path_rewritten".to_string(),
        )
    })?;

    // TASK-83: buffered (`.bytes()` below) — same miss as stt.
    let resp = state
        .http_json
        .post(url)
        .header(header::CONTENT_TYPE, "application/json")
        .json(&json!({
            "text": text,
            "voice": state.voice_profile,
        }))
        .send()
        .await
        .map_err(|err| {
            tracing::error!(error = %err, "tts daemon unreachable");
            (
                StatusCode::BAD_GATEWAY,
                "tts daemon unreachable".to_string(),
            )
        })?;

    let status = resp.status();
    if !status.is_success() {
        // Try to extract a daemon error JSON; fall back to the body text.
        let body = resp.text().await.unwrap_or_default();
        let err_msg = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v.get("error").and_then(|v| v.as_str()).map(str::to_string))
            .unwrap_or(body);
        tracing::error!(%status, %err_msg, "tts daemon error");
        let code = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        return Err((code, format!("tts_failed: {err_msg}")));
    }

    // Forward audio bytes with whatever content-type the daemon returned
    // (audio/mpeg for xAI). If no content-type, default to audio/mpeg.
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("audio/mpeg")
        .to_string();

    let audio = resp
        .bytes()
        .await
        .map_err(|err| (StatusCode::BAD_GATEWAY, format!("tts read failed: {err}")))?;

    Ok(([(header::CONTENT_TYPE, content_type)], audio))
}

#[cfg(test)]
mod tests {
    // Path normalisation (the backslash hole and `upstream_url`) and the
    // auth-off cross-site gate: their own file, so slices on this module do
    // not collide with it.
    mod daemon_body;
    mod extensions;
    mod handed_on;
    mod path_csrf;

    use super::{
        build_app, config_payload, constant_time_eq, decode_segment, has_dot_segment,
        is_hashed_asset, livekit_token_daemon_path, percent_encode_path_segment,
        read_observer_token, session_auth_gate, sse_no_buffer_headers, wasm_headers, AppState,
        SignIn, CALL_PLACE_DAEMON_PATH, WASM_CACHE_CONTROL,
    };
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use axum::{
        body::{to_bytes, Body, Bytes},
        http::{header, HeaderMap, Method, Request, StatusCode, Uri},
        middleware,
        routing::{get, post},
        Router,
    };
    use base64::Engine;
    use tower::ServiceExt; // for `oneshot`

    // Cross-layer SSE resume through the real proxy app over a real socket
    // (MP15): replay, reset-required propagation, split UTF-8, streaming
    // backpressure, disconnect cleanup and auth non-forwarding.
    mod sse_resume;

    // Room attachments through the wildcard forwarder (the raw-bytes upload
    // lane and the header-preserving download lane): its own file too.
    mod room_attachments_route;

    // `POST .../close` through the proxy (Rooms DoD 4.3): its own file, so the
    // many open slices on this module do not collide with it.
    mod room_close_route;

    // The request-header helpers behind the session cookie and its Secure
    // flag (`cookie_value`, `first_forwarded_value`, `request_is_https`):
    // direct unit tests over built HeaderMaps, no router.
    mod session_cookie_headers;

    // What `/health` passes on from the daemon.
    mod health;

    // The tag that spares an open sessions panel an unchanged list.
    mod session_list;

    // The pause after repeated failed sign-ins, and one session per login.
    mod sign_in_pause;

    fn write_private_fixture(path: &std::path::Path, value: &str) {
        use std::io::Write;
        let mut file = super::create_session_secret_file(path).unwrap();
        file.write_all(value.as_bytes()).unwrap();
        file.sync_all().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_proxy_profile_uses_absolute_home_or_userprofile() {
        use std::ffi::OsString;
        let profile = OsString::from(r"C:\Users\Coworker");
        assert_eq!(
            super::profile_home(None, Some(profile.clone())),
            Some(PathBuf::from(&profile))
        );
        assert_eq!(
            super::profile_home(Some("relative".into()), Some(profile)),
            Some(PathBuf::from(r"C:\Users\Coworker"))
        );
        assert_eq!(
            super::profile_home(
                Some(r"D:\Explicit".into()),
                Some(r"C:\Users\Coworker".into())
            ),
            Some(PathBuf::from(r"D:\Explicit"))
        );
        assert_eq!(super::profile_home(None, Some("relative".into())), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_proxy_secret_is_private_and_survives_restart_without_repairing_unsafe_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("session-secret");
        let first = super::load_or_create_session_secret(&path).unwrap();
        assert!(!first.is_empty());
        assert_eq!(super::load_or_create_session_secret(&path).unwrap(), first);
        assert_eq!(read_observer_token(&path).unwrap(), first);
        let original = std::fs::read(&path).unwrap();
        let hardlink = root.path().join("hardlink");
        std::fs::hard_link(&path, &hardlink).unwrap();
        assert!(super::load_or_create_session_secret(&path).is_err());
        assert!(read_observer_token(&path).is_err());
        std::fs::remove_file(&hardlink).unwrap();
        let link = root.path().join("symlink");
        std::os::windows::fs::symlink_file(&path, &link).unwrap();
        assert!(read_observer_token(&link).is_err());
        assert!(super::load_or_create_session_secret(&link).is_err());
        let loose = root.path().join("inherited");
        std::fs::write(&loose, b"synthetic-inherited").unwrap();
        assert!(super::load_or_create_session_secret(&loose).is_err());
        assert_eq!(std::fs::read(&loose).unwrap(), b"synthetic-inherited");
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert!(read_observer_token(root.path()).is_err());
    }

    /// Build a router that returns a tiny body for any path, wrapped in the
    /// `wasm_headers` layer, so we can assert the layer's header rewriting per
    /// request path without touching the real ServeDir.
    fn wasm_test_router() -> Router {
        Router::new()
            .fallback(get(|| async {
                // Simulate ServeDir's default: a 200 with some other content-type.
                (
                    [(header::CONTENT_TYPE, "application/octet-stream")],
                    Body::from(vec![0x00, 0x61, 0x73, 0x6d]),
                )
            }))
            .layer(middleware::from_fn(wasm_headers))
    }

    #[tokio::test]
    async fn agent_events_resume_forwards_last_event_id_to_daemon() {
        use axum::response::{IntoResponse, Response};
        use serde_json::{json, Value};

        async fn echo(uri: Uri, headers: HeaderMap) -> Response {
            let body = format!(
                "id: 9\ndata: {}\n\n",
                json!({
                    "query": uri.query(),
                    "last_event_id": headers.get("last-event-id").and_then(|v| v.to_str().ok()),
                    "cookie": headers.contains_key(header::COOKIE),
                })
            );
            ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
        }
        let upstream = Router::new().route("/v1/agent/events", get(echo));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        let mut state = auth_test_state();
        Arc::get_mut(&mut state)
            .expect("sole state owner")
            .daemon_url = format!("http://{addr}");
        let dist = tempfile::tempdir().expect("dist tempdir");
        let app = build_app(state, dist.path());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/agent/events?session_id=session-1&replay=1")
                    .header(header::COOKIE, "ocean_session=test-session")
                    .header("last-event-id", "1842")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8_lossy(&body);
        let data = text
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .expect("one data frame");
        let seen: Value = serde_json::from_str(data).unwrap();
        assert_eq!(seen["query"], "session_id=session-1&replay=1");
        assert_eq!(seen["last_event_id"], "1842");
        assert_eq!(seen["cookie"], false);
        assert!(text.contains("id: 9"));
    }

    /// ocean-os ROADMAP (Observatory): end-to-end event resume through the
    /// proxy. A browser reconnecting the Observatory tail sends
    /// `Last-Event-ID`; the proxy must hand that exact cursor to the daemon
    /// (with the server-side observer token, never the browser's) so the
    /// daemon's durable replay resumes where the client left off.
    #[tokio::test]
    async fn observatory_tail_resume_forwards_last_event_id_to_the_daemon() {
        use axum::response::{IntoResponse, Response};
        use serde_json::{json, Value};

        async fn echo(headers: HeaderMap) -> Response {
            let body = format!(
                "id: 1\ndata: {}\n\n",
                json!({
                    "last_event_id": headers.get("last-event-id").and_then(|v| v.to_str().ok()),
                    "authorization": headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()),
                    "cookie": headers.contains_key(header::COOKIE),
                })
            );
            ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
        }
        let upstream = Router::new().route("/v1/observatory/events", get(echo));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        let credential_dir = tempfile::tempdir().expect("tempdir");
        let token_path = credential_dir.path().join("observatory-token");
        write_private_fixture(&token_path, "server-side-observer\n");
        let mut state = auth_test_state();
        let inner = Arc::get_mut(&mut state).expect("sole state owner");
        inner.daemon_url = format!("http://{addr}");
        inner.observer_token_path = token_path;
        let dist = tempfile::tempdir().expect("dist tempdir");
        let app = build_app(state, dist.path());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/observatory/events")
                    .header(header::COOKIE, "ocean_session=test-session")
                    .header(header::AUTHORIZATION, "Bearer browser-forged")
                    .header("last-event-id", "1842")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&body);
        let data = text
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .expect("one data frame");
        let seen: Value = serde_json::from_str(data).unwrap();
        assert_eq!(
            seen["last_event_id"], "1842",
            "resume cursor reaches the daemon"
        );
        assert_eq!(
            seen["authorization"], "Bearer server-side-observer",
            "the daemon sees the server-side token, never the browser's"
        );
        assert_eq!(seen["cookie"], false);
        assert!(
            text.contains("id: 1"),
            "event ids pass through for the next resume"
        );
    }

    /// Every `/v1` path the SURFACE builds must be carried by this table.
    ///
    /// In the shipped PWA `daemon_url` is empty, so every daemon call is
    /// same-origin and lands here. A path this table does not carry falls
    /// through to `ServeDir` and answers 404 with an EMPTY BODY — which every
    /// caller on the surface decodes as "nothing here", not as an error. The
    /// feature does not fail loudly; it renders blank.
    ///
    /// This is the guard that was missing: it reads the surface's own URL
    /// builders and fails HERE, at `cargo test`, instead of in production.
    ///
    /// Paths are compared with `{param}` segments wildcarded, because the
    /// surface interpolates values where the router declares parameters.
    #[test]
    fn every_surface_v1_path_is_routed() {
        // What this table carries — the PRODUCTION router only. The file also
        // holds stub daemons in its test module that register `/v1/...` paths
        // of their own; counting those would let a production route be deleted
        // while a fixture that happens to register the same path kept this
        // guard green.
        let src = include_str!("main.rs").replace("\r\n", "\n");
        let production = src
            .split("#[cfg(test)]")
            .next()
            .expect("production half of the module");
        let router = production
            .split_once("fn build_app(")
            .expect("build_app")
            .1
            .split_once("\n}\n")
            .expect("end of build_app")
            .0;
        let mut routed: Vec<String> = Vec::new();
        for chunk in router.split(".route(").skip(1) {
            let path = chunk
                .split_once('"')
                .and_then(|(_, rest)| rest.split_once('"'))
                .map(|(path, _)| path)
                .unwrap_or_default();
            if path.starts_with("/v1") {
                routed.push(path.to_string());
            }
        }
        assert!(
            routed.len() > 20,
            "route scan found only {} /v1 routes in build_app — the scan itself \
             is broken, not the table",
            routed.len()
        );

        // Paths the surface builds that deliberately bypass this proxy. Each
        // needs a reason; an entry without one is a hole, not an exemption.
        const NOT_PROXIED: &[(&str, &str)] = &[
            (
                "/v1/devices/self",
                "only the daemon's door for connected devices has it, and the app asks only there",
            ),
            (
                "/v1/devices/self/alerts",
                "as /v1/devices/self: alerts are for connected devices",
            ),
            (
                "/v1/voice/stt",
                "no-proxy route: with a proxy present the surface calls /api/stt",
            ),
            (
                "/v1/voice/tts",
                "no-proxy route: with a proxy present the surface calls /api/tts",
            ),
        ];

        // What the surface asks for: EVERY Rust source in the UI crate, walked
        // at test time so a module added tomorrow is covered without editing
        // this list. Only code lines count — a `//` line naming a route is
        // documentation, and scraping it yields fragments like `/v1/...`.
        let ui_src =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../ocean-surface-ui/src");
        let mut files = Vec::new();
        let mut stack = vec![ui_src.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("read UI source dir") {
                let path = entry.expect("dir entry").path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    files.push(path);
                }
            }
        }
        assert!(
            files.len() > 20,
            "found only {} UI sources under {} — the walk is broken",
            files.len(),
            ui_src.display()
        );

        let wildcard = |p: &str| -> String {
            let mut out = String::new();
            let mut depth = 0usize;
            for ch in p.chars() {
                match ch {
                    '{' => {
                        depth += 1;
                        if depth == 1 {
                            out.push('*');
                        }
                    }
                    '}' => depth = depth.saturating_sub(1),
                    c if depth == 0 => out.push(c),
                    _ => {}
                }
            }
            out.trim_end_matches('/').to_string()
        };
        let carries = |want: &str| -> bool {
            routed.iter().any(|r| {
                let r = wildcard(r);
                // `/v1/rooms/persistent/*` (from `{*rest}`) covers everything
                // beneath it.
                r == want || (r.ends_with('*') && want.starts_with(r.trim_end_matches('*')))
            })
        };

        let mut missing: Vec<String> = Vec::new();
        for file in &files {
            let text = std::fs::read_to_string(file).expect("read UI source");
            let rel = file
                .strip_prefix(&ui_src)
                .unwrap_or(file)
                .display()
                .to_string();
            let lines: Vec<&str> = text.lines().collect();
            // Skip `#[cfg(test)] mod … { … }` SPANS, not everything after the
            // first marker: a file may put `#[cfg(test)]` on a single fn long
            // before its test module, or keep production code BETWEEN two test
            // modules. A column-0 closing brace ends the span — `cargo fmt
            // --check` is a CI gate, so that shape holds.
            let mut in_test_mod = false;
            for (n, line) in lines.iter().enumerate() {
                if in_test_mod {
                    if *line == "}" {
                        in_test_mod = false;
                    }
                    continue;
                }
                if *line == "#[cfg(test)]" {
                    let next = lines[n + 1..].iter().find(|l| !l.trim().is_empty());
                    if next.is_some_and(|l| {
                        let l = l.trim_start();
                        l.starts_with("mod ")
                            || l.starts_with("pub mod ")
                            || l.starts_with("pub(crate) mod ")
                    }) {
                        in_test_mod = true;
                        continue;
                    }
                }
                if line.trim_start().starts_with("//") {
                    continue;
                }
                for (idx, _) in line.match_indices("/v1/") {
                    // An absolute URL with a literal host is some other
                    // service's API (OpenAI Realtime's `/v1/realtime/calls`),
                    // not a daemon path. A templated host (`{base}`, `{host}`)
                    // is still ours and is still checked.
                    let before = &line[..idx];
                    if let Some(scheme) = before.rfind("://") {
                        let host = &before[scheme + 3..];
                        if !host.is_empty() && !host.contains(['{', '"', ' ']) {
                            continue;
                        }
                    }
                    let tail = &line[idx..];
                    let end = tail
                        .find(|c: char| !(c.is_ascii_alphanumeric() || "/_-{}".contains(c)))
                        .unwrap_or(tail.len());
                    let want = wildcard(&tail[..end]);
                    // A trailing interpolation means the path continues past
                    // what is visible here; too short means a prose fragment.
                    if want.matches('/').count() < 2 || want.ends_with('*') {
                        continue;
                    }
                    if carries(&want) || NOT_PROXIED.iter().any(|(p, _)| *p == want) {
                        continue;
                    }
                    let hit = format!("{want}  ({rel})");
                    if !missing.contains(&hit) {
                        missing.push(hit);
                    }
                }
            }
        }

        assert!(
            missing.is_empty(),
            "the surface calls {} /v1 path(s) this proxy does not route. On web \
             each answers 404 with an empty body and renders as blank, not as \
             an error. Route each in build_app, or — only if it deliberately \
             bypasses the proxy — add it to NOT_PROXIED with the reason:\n  {}",
            missing.len(),
            missing.join("\n  ")
        );
    }

    #[tokio::test]
    async fn room_read_cursor_patch_preserves_method_body_and_auth_boundary() {
        use serde_json::Value;
        async fn echo(req: Request<Body>) -> axum::Json<Value> {
            let method = req.method().to_string();
            let uri = req.uri().to_string();
            let cookie = req.headers().contains_key(header::COOKIE);
            let operator = req.headers().contains_key("x-ocean-operator");
            let body = axum::body::to_bytes(req.into_body(), 1024).await.unwrap();
            axum::Json(serde_json::json!({
                "method": method, "uri": uri, "cookie": cookie, "operator": operator,
                "body": serde_json::from_slice::<Value>(&body).unwrap(),
            }))
        }
        let upstream = Router::new().route(
            "/v1/rooms/persistent/r1/read-cursor",
            axum::routing::patch(echo),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        let mut state = auth_test_state();
        Arc::get_mut(&mut state).unwrap().daemon_url = format!("http://{addr}");
        let dist = tempfile::tempdir().unwrap();
        let app = build_app(state, dist.path());
        let request = |authenticated| {
            let mut req = Request::builder()
                .method("PATCH")
                .uri("/v1/rooms/persistent/r1/read-cursor?test=1")
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-ocean-operator", "browser-forged");
            if authenticated {
                req = req.header(header::COOKIE, "ocean_session=test-session");
            }
            req.body(Body::from(r#"{"read_seq":40}"#)).unwrap()
        };
        let unauthenticated = app.clone().oneshot(request(false)).await.unwrap();
        assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
        let response = app.oneshot(request(true)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let seen: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            seen,
            serde_json::json!({
                "method": "PATCH", "uri": "/v1/rooms/persistent/r1/read-cursor?test=1",
                "body": {"read_seq": 40}, "cookie": false, "operator": false,
            })
        );
        server.abort();
    }

    /// A stub daemon that records the path of every request it receives, so a
    /// test can assert what the proxy actually FORWARDED rather than what it
    /// was sent. Its fallback answers everything, which is the point: a path
    /// that escaped the allow-list must show up here instead of 404ing quietly.
    async fn spawn_recording_daemon() -> (
        String,
        Arc<std::sync::Mutex<Vec<String>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec = seen.clone();
        let app = Router::new().fallback(move |uri: Uri| {
            let rec = rec.clone();
            async move {
                rec.lock()
                    .expect("record lock")
                    .push(uri.path().to_string());
                axum::Json(serde_json::json!({ "ok": true }))
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind stub daemon");
        let addr = listener.local_addr().expect("stub addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), seen, handle)
    }

    /// Axum matches `%2e%2e` as an ordinary `{project_id}` or `{sha}` capture,
    /// but the URL parser the forward goes through treats `%2e%2e` as `..` and
    /// collapses it — so forwarding the request's own path would let
    /// `/v1/repo/github/%2e%2e/pulls` arrive upstream as `/v1/repo/pulls`, a
    /// route this proxy never allowed. Refused at the proxy, nothing reaches
    /// the daemon; the legitimate shape still arrives intact, query included.
    #[tokio::test]
    async fn github_routes_refuse_dot_segments_before_they_collapse_upstream() {
        let dist = tempfile::tempdir().expect("tempdir");
        let (daemon, seen, _handle) = spawn_recording_daemon().await;
        let mut state = auth_test_state();
        Arc::get_mut(&mut state).expect("sole owner").daemon_url = daemon;
        let app = build_app(state, dist.path());
        let get = |uri: &str| {
            Request::builder()
                .uri(uri)
                .header(header::COOKIE, "ocean_session=test-session")
                .body(Body::empty())
                .unwrap()
        };

        for uri in [
            "/v1/repo/github/%2e%2e/pulls",
            "/v1/repo/github/%2E%2E/pulls",
            "/v1/repo/github/.%2e/commits",
            "/v1/repo/github/p1/head-sha/%2e%2e/checks",
            "/v1/repo/github/%2e%2e/pulls/%2e%2e/reviews",
        ] {
            let resp = app.clone().oneshot(get(uri)).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::BAD_REQUEST,
                "{uri} must be refused at the proxy"
            );
        }
        assert!(
            seen.lock().expect("seen").is_empty(),
            "a dot-segment request reached the daemon as: {:?}",
            seen.lock().expect("seen")
        );

        let ok = app
            .clone()
            .oneshot(get("/v1/repo/github/p1/pulls?state=open"))
            .await
            .unwrap();
        assert_eq!(
            ok.status(),
            StatusCode::OK,
            "the real shape must still pass"
        );
        assert_eq!(
            seen.lock().expect("seen").as_slice(),
            ["/v1/repo/github/p1/pulls".to_string()],
        );

        // The sibling routes forward with their query intact.
        for (uri, upstream) in [
            ("/v1/fs/file?path=README.md", "/v1/fs/file"),
            (
                "/v1/agent/history/search?q=hello&limit=20",
                "/v1/agent/history/search",
            ),
        ] {
            seen.lock().expect("seen").clear();
            let resp = app.clone().oneshot(get(uri)).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "{uri}");
            assert_eq!(
                seen.lock().expect("seen").as_slice(),
                [upstream.to_string()]
            );
        }
    }

    fn auth_test_state() -> Arc<AppState> {
        Arc::new(AppState {
            http: reqwest::Client::new(),
            http_json: reqwest::Client::new(),
            voice_profile: "leo".to_string(),
            daemon_url: "http://127.0.0.1:4780".to_string(),
            default_livekit_room_id: "project:surface-test".to_string(),
            tldraw_sync_uri: None,
            maps_key: None,
            maps_map_id: "DEMO_MAP_ID".to_string(),
            basic_auth: Some(("ocean".to_string(), "surface".to_string())),
            sign_in: SignIn::in_memory("test-session"),
            secure_cookie: true,
            observer_token_path: PathBuf::from("/not-used-in-auth-tests"),
            operator_key_path: PathBuf::from("/not-used-operator-key"),
        })
    }

    struct ForwardedRequest {
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        body: Bytes,
    }

    struct RequestStatusFixture {
        app: Router,
        address: std::net::SocketAddr,
        received: Arc<Mutex<Vec<ForwardedRequest>>>,
        upstream: tokio::task::JoinHandle<()>,
        _dist: tempfile::TempDir,
    }

    impl Drop for RequestStatusFixture {
        fn drop(&mut self) {
            self.upstream.abort();
        }
    }

    async fn request_status_fixture(
        status: StatusCode,
        response_body: &'static str,
    ) -> RequestStatusFixture {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let received = Arc::new(Mutex::new(Vec::new()));
        let capture = received.clone();
        // Only the disposable upstream is synthetic. Requests under test go
        // through build_app's actual routes and authentication middleware.
        let daemon = Router::new().fallback(move |request: Request<Body>| {
            let capture = capture.clone();
            async move {
                let (parts, body) = request.into_parts();
                let body = to_bytes(body, 1024).await.unwrap();
                capture.lock().unwrap().push(ForwardedRequest {
                    method: parts.method,
                    uri: parts.uri,
                    headers: parts.headers,
                    body,
                });
                (
                    status,
                    [(header::CONTENT_TYPE, "application/json")],
                    response_body,
                )
            }
        });
        let upstream = tokio::spawn(async move {
            axum::serve(listener, daemon).await.unwrap();
        });
        let dist = tempfile::tempdir().unwrap();
        let mut state = auth_test_state();
        let fixture_state = Arc::get_mut(&mut state).unwrap();
        fixture_state.daemon_url = format!("http://{address}/");
        fixture_state.http_json = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .unwrap();
        fixture_state.observer_token_path = dist.path().join("absent-fixture-observer-token");
        RequestStatusFixture {
            app: build_app(state, dist.path()),
            address,
            received,
            upstream,
            _dist: dist,
        }
    }

    /// The five coding-plan shapes reach the daemon through the real router
    /// with the proxy's own operator key and nothing the browser sent; any
    /// other shape under `/v1/auth/providers` is refused here, the lane stays
    /// behind the login, and a proxy without login attaches nothing.
    #[tokio::test]
    async fn coding_plan_routes_forward_only_the_server_side_key() {
        use serde_json::Value;
        async fn echo(req: Request<Body>) -> axum::Json<Value> {
            let headers = req.headers();
            axum::Json(serde_json::json!({
                "method": req.method().as_str(),
                "path": req.uri().to_string(),
                "operator": headers.get("x-ocean-operator").and_then(|v| v.to_str().ok()),
                "cookie": headers.contains_key(header::COOKIE),
                "origin": headers.contains_key(header::ORIGIN),
                "referer": headers.contains_key(header::REFERER),
            }))
        }
        let upstream = Router::new()
            .route("/v1/auth/providers", get(echo))
            .route("/v1/auth/providers/{p}/login", post(echo))
            .route("/v1/auth/providers/{p}/logout", post(echo))
            .route("/v1/auth/providers/{p}/login/{a}", get(echo).delete(echo));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

        let credential_dir = tempfile::tempdir().expect("credential tempdir");
        let key_path = credential_dir.path().join("operator.key");
        std::fs::write(&key_path, "proxy-owned-authority\n").unwrap();
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let dist = tempfile::tempdir().expect("dist tempdir");

        for login in [true, false] {
            let mut state = auth_test_state();
            let inner = Arc::get_mut(&mut state).expect("sole state owner");
            inner.daemon_url = format!("http://{addr}");
            inner.operator_key_path = key_path.clone();
            inner.http_json = reqwest::Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(2))
                .build()
                .unwrap();
            if !login {
                inner.basic_auth = None;
            }
            let app = build_app(state, dist.path());

            for (method, uri) in [
                ("GET", "/v1/auth/providers"),
                ("POST", "/v1/auth/providers/claude/login"),
                ("GET", "/v1/auth/providers/claude/login/abc123"),
                ("DELETE", "/v1/auth/providers/claude/login/abc123"),
                ("POST", "/v1/auth/providers/codex/logout"),
                ("POST", "/v1/auth/providers/codex/login?account=work"),
            ] {
                let mutating = method != "GET";
                let forged = || {
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header(header::COOKIE, "ocean_session=test-session")
                        .header("x-ocean-operator", "browser-forged")
                };
                // Without the login, the auth-off cross-site gate refuses a
                // mutation that names a foreign browser source before any
                // lane logic runs; it must never reach the daemon.
                if !login && mutating {
                    let response = app
                        .clone()
                        .oneshot(
                            forged()
                                .header(header::ORIGIN, "https://evil.example")
                                .header(header::REFERER, "https://evil.example/page")
                                .body(Body::empty())
                                .unwrap(),
                        )
                        .await
                        .unwrap();
                    assert_eq!(
                        response.status(),
                        StatusCode::FORBIDDEN,
                        "login={login} {method} {uri}"
                    );
                    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
                    let seen: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(seen["error"], "cross_site_mutation_refused");
                }
                // Behind the login every shape forwards whatever the browser
                // named; without it, a headerless mutation (no browser source)
                // is admitted and the lane still attaches nothing.
                let mut request = forged();
                if login || !mutating {
                    request = request
                        .header(header::ORIGIN, "https://evil.example")
                        .header(header::REFERER, "https://evil.example/page");
                }
                let response = app
                    .clone()
                    .oneshot(request.body(Body::empty()).unwrap())
                    .await
                    .unwrap();
                assert_eq!(
                    response.status(),
                    StatusCode::OK,
                    "login={login} {method} {uri}"
                );
                let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
                let seen: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(seen["method"], method);
                assert_eq!(seen["path"], uri);
                let expected = login.then_some("proxy-owned-authority");
                assert_eq!(
                    seen["operator"].as_str(),
                    expected,
                    "login={login} {method} {uri}"
                );
                assert_eq!(seen["cookie"], false);
                assert_eq!(seen["origin"], false);
                assert_eq!(seen["referer"], false);
            }

            // Outside the five shapes: refused here, never forwarded.
            for (method, uri) in [
                ("PUT", "/v1/auth/providers/claude/login/abc"),
                ("POST", "/v1/auth/providers"),
                ("GET", "/v1/auth/providers/claude/logout"),
                ("POST", "/v1/auth/providers/%2e%2e/login"),
            ] {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method(method)
                            .uri(uri)
                            .header(header::COOKIE, "ocean_session=test-session")
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert!(
                    response.status().is_client_error(),
                    "login={login} {method} {uri}: {}",
                    response.status()
                );
            }
        }

        // The whole lane stays behind the login.
        let mut state = auth_test_state();
        let inner = Arc::get_mut(&mut state).expect("sole state owner");
        inner.daemon_url = format!("http://{addr}");
        inner.operator_key_path = key_path.clone();
        let app = build_app(state, dist.path());
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/auth/providers")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        // An unreadable key fails closed before forwarding, as JSON the page
        // can turn into a sentence.
        let mut state = auth_test_state();
        let inner = Arc::get_mut(&mut state).expect("sole state owner");
        inner.daemon_url = format!("http://{addr}");
        inner.operator_key_path = credential_dir.path().join("absent.key");
        let app = build_app(state, dist.path());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/auth/providers")
                    .header(header::COOKIE, "ocean_session=test-session")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let seen: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(seen["error"], "operator_credential_unavailable");
    }

    /// Owner mutations through the authenticated proxy carry the daemon's Room
    /// operator key from its mode-0600 file, and so do turns, for their place ahead
    /// of jobs; nothing else does, a browser cannot supply its own, and a proxy
    /// without login attaches nothing.
    #[tokio::test]
    async fn owner_mutations_and_turns_carry_the_operator_key_only_for_the_logged_in_session() {
        for login in [true, false] {
            let fixture = request_status_fixture(StatusCode::OK, "{}").await;
            let mut state = auth_test_state();
            let fixture_state = Arc::get_mut(&mut state).unwrap();
            let key_path = fixture._dist.path().join("operator.key");
            write_private_fixture(&key_path, "fixture-operator-key\n");
            fixture_state.operator_key_path = key_path;
            fixture_state.daemon_url = format!("http://{}/", fixture.address);
            fixture_state.http_json = reqwest::Client::builder()
                .no_proxy()
                .timeout(std::time::Duration::from_secs(2))
                .build()
                .unwrap();
            if !login {
                fixture_state.basic_auth = None;
            }
            let app = build_app(state, fixture._dist.path());
            let cases = [
                (Method::PUT, "/v1/me", true),
                (
                    Method::POST,
                    "/v1/rooms/persistent/r1/runs/run-1/permission",
                    true,
                ),
                (
                    Method::PUT,
                    "/v1/rooms/persistent/r1/agents/helper/settings",
                    true,
                ),
                (Method::POST, "/v1/agent/turns", true),
                (Method::POST, "/v1/agent/sessions", false),
                (Method::POST, "/v1/rooms/persistent/r1/messages", false),
                (
                    Method::POST,
                    "/v1/rooms/persistent/r1/runs/run-1/cancel",
                    false,
                ),
                (
                    Method::GET,
                    "/v1/rooms/persistent/r1/agents/helper/settings",
                    false,
                ),
            ];
            for (method, uri, owner) in cases {
                let response = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method(method.clone())
                            .uri(uri)
                            .header(header::COOKIE, "ocean_session=test-session")
                            .header("x-ocean-operator", "browser-forged-key")
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(Body::from("{}"))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK, "{method} {uri}");
                let received = fixture.received.lock().unwrap().pop().expect("forwarded");
                assert_eq!(received.uri.path(), uri);
                let forwarded = received
                    .headers
                    .get("x-ocean-operator")
                    .map(|v| v.to_str().unwrap().to_owned());
                let expected = (owner && login).then(|| "fixture-operator-key".to_owned());
                assert_eq!(forwarded, expected, "login={login} {method} {uri}");
                assert!(!received.headers.contains_key("cookie"));
            }
        }

        // Without a valid session nothing reaches the daemon.
        let fixture = request_status_fixture(StatusCode::OK, "{}").await;
        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/v1/me")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(fixture.received.lock().unwrap().is_empty());

        // An unreadable key fails closed before forwarding.
        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/v1/me")
                    .header(header::COOKIE, "ocean_session=test-session")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(fixture.received.lock().unwrap().is_empty());

        // A turn goes on without it, and so it does to another computer.
        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/agent/turns")
                    .header(header::COOKIE, "ocean_session=test-session")
                    .header("x-ocean-operator", "browser-forged-key")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let received = fixture.received.lock().unwrap().pop().expect("forwarded");
        assert!(!received.headers.contains_key("x-ocean-operator"));
    }

    /// The name leads to the fixture here, as the name of another computer would to that.
    #[tokio::test]
    async fn a_turn_for_a_daemon_on_another_computer_carries_no_key() {
        let fixture = request_status_fixture(StatusCode::OK, "{}").await;
        let address: std::net::SocketAddr = fixture.address.to_string().parse().unwrap();
        let key_path = fixture._dist.path().join("operator.key");
        write_private_fixture(&key_path, "fixture-operator-key\n");
        for (host, expected) in [("localhost", true), ("studio.example", false)] {
            let mut state = auth_test_state();
            let fixture_state = Arc::get_mut(&mut state).unwrap();
            fixture_state.operator_key_path = key_path.clone();
            fixture_state.daemon_url = format!("http://{host}:{}", address.port());
            fixture_state.http_json = reqwest::Client::builder()
                .no_proxy()
                .resolve(host, address)
                .build()
                .unwrap();
            let request = Request::builder()
                .method(Method::POST)
                .uri("/v1/agent/turns")
                .header(header::COOKIE, "ocean_session=test-session")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap();
            let app = build_app(state, fixture._dist.path());
            assert_eq!(app.oneshot(request).await.unwrap().status(), StatusCode::OK);
            let received = fixture.received.lock().unwrap().pop().expect("forwarded");
            let has_key = received.headers.contains_key("x-ocean-operator");
            assert_eq!(has_key, expected, "{host}");
        }
    }

    #[tokio::test]
    async fn request_status_get_preserves_upstream_status_bytes_and_raw_query() {
        for (status, body, uri) in [
            (
                StatusCode::OK,
                "{\n \"ok\":true, \"requests\":[{\"request_id\":\"fixture-request\",\"session_id\":\"fixture-session\",\"state\":\"running\"}]\n}",
                "/v1/requests",
            ),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "{ \"ok\": false, \"error\": \"fixture_unavailable\" }\n",
                "/v1/requests?session_id=a%2Fb&cursor=c%2Bd&all=1&all=2&empty=",
            ),
        ] {
            let fixture = request_status_fixture(status, body).await;
            let response = fixture
                .app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .header(header::COOKIE, "ocean_session=test-session")
                        // Valid login remains the boundary for unfamiliar public
                        // transports; none of these headers belongs upstream.
                        .header(header::ORIGIN, "https://unfamiliar-device.example")
                        .header(header::HOST, "surface.example")
                        .header("x-forwarded-for", "192.0.2.12")
                        .header("x-ocean-operator-key", "synthetic-unused-key")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), status);
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
            assert_eq!(
                to_bytes(response.into_body(), 4096).await.unwrap().as_ref(),
                body.as_bytes()
            );
            let received = fixture.received.lock().unwrap();
            assert_eq!(received.len(), 1);
            assert_eq!(received[0].method, Method::GET);
            assert_eq!(received[0].uri.to_string(), uri);
            assert!(received[0].body.is_empty());
            assert_ne!(received[0].headers[header::HOST], "surface.example");
            for name in [
                "cookie",
                "authorization",
                "origin",
                "x-forwarded-for",
                "x-ocean-operator-key",
            ] {
                assert!(
                    !received[0].headers.contains_key(name),
                    "{name} must not be forwarded"
                );
            }
        }
    }

    #[tokio::test]
    async fn request_status_get_keeps_cancel_and_rejects_unregistered_methods_and_paths() {
        let body = "{ \"ok\": true, \"cancelled\": true }\n";
        let fixture = request_status_fixture(StatusCode::ACCEPTED, body).await;
        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/requests/fixture-request/cancel?ignored=1")
                    .header(header::AUTHORIZATION, valid_basic_auth_header())
                    .body(Body::from("ignored client body"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        assert_eq!(
            to_bytes(response.into_body(), 4096).await.unwrap().as_ref(),
            body.as_bytes()
        );
        {
            let received = fixture.received.lock().unwrap();
            assert_eq!(received.len(), 1);
            assert_eq!(received[0].method, Method::POST);
            assert_eq!(
                received[0].uri.to_string(),
                "/v1/requests/fixture-request/cancel"
            );
            assert!(received[0].body.is_empty());
            assert_eq!(
                received[0].headers[header::CONTENT_TYPE],
                "application/json"
            );
            assert!(!received[0].headers.contains_key(header::AUTHORIZATION));
        }
        for (method, uri, expected) in [
            (Method::POST, "/v1/requests", StatusCode::METHOD_NOT_ALLOWED),
            (
                Method::GET,
                "/v1/requests/fixture-request/cancel",
                StatusCode::METHOD_NOT_ALLOWED,
            ),
            (
                Method::GET,
                "/v1/requests/fixture-request",
                StatusCode::NOT_FOUND,
            ),
        ] {
            let response = fixture
                .app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header(header::COOKIE, "ocean_session=test-session")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
        }
        assert_eq!(fixture.received.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn request_status_routes_require_existing_login_before_upstream_access() {
        let fixture = request_status_fixture(StatusCode::OK, "upstream must not be reached").await;
        for (method, uri) in [
            (Method::GET, "/v1/requests"),
            (Method::POST, "/v1/requests/fixture-request/cancel"),
            (Method::GET, "/v1/browser/screencast"),
            (Method::POST, "/v1/browser/input"),
        ] {
            for cookie in [None, Some("ocean_session=wrong-session")] {
                let mut request = Request::builder().method(method.clone()).uri(uri);
                if let Some(cookie) = cookie {
                    request = request.header(header::COOKIE, cookie);
                }
                let body = if uri == "/v1/browser/input" {
                    Body::from(r#"{"kind":"click","x":10,"y":20}"#)
                } else {
                    Body::empty()
                };
                let response = fixture
                    .app
                    .clone()
                    .oneshot(request.body(body).unwrap())
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
                assert!(response.headers().get(header::WWW_AUTHENTICATE).is_none());
                assert_eq!(
                    to_bytes(response.into_body(), 4096).await.unwrap().as_ref(),
                    b"authentication required"
                );
            }
        }
        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/requests")
                    .header(header::ACCEPT, "text/html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(response.headers()[header::LOCATION], "/login");
        assert!(!super::is_public_boot_asset("/v1/requests"));
        assert!(fixture.received.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn browser_input_is_forwarded_through_the_authenticated_production_route() {
        let body = r#"{"kind":"click","x":10,"y":20}"#;
        let upstream_body = "{\"ok\":true}\n";
        let fixture = request_status_fixture(StatusCode::ACCEPTED, upstream_body).await;
        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_address = proxy_listener.local_addr().unwrap();
        let app = fixture.app.clone();
        let proxy_server = tokio::spawn(async move {
            axum::serve(proxy_listener, app).await.unwrap();
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let response = client
            .post(format!("http://{proxy_address}/v1/browser/input"))
            .header(reqwest::header::COOKIE, "ocean_session=test-session")
            .header(
                reqwest::header::AUTHORIZATION,
                "Bearer synthetic-client-token",
            )
            .header(reqwest::header::ORIGIN, "https://surface.example")
            .header("x-ocean-operator-key", "synthetic-unused-key")
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        assert_eq!(
            response.bytes().await.unwrap().as_ref(),
            upstream_body.as_bytes()
        );
        proxy_server.abort();
        let _ = proxy_server.await;

        let received = fixture.received.lock().unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].method, Method::POST);
        assert_eq!(received[0].uri.to_string(), "/v1/browser/input");
        assert_eq!(received[0].body.as_ref(), body.as_bytes());
        assert_eq!(
            received[0].headers[header::CONTENT_TYPE],
            "application/json"
        );
        for name in ["cookie", "authorization", "origin", "x-ocean-operator-key"] {
            assert!(
                !received[0].headers.contains_key(name),
                "{name} must not be forwarded"
            );
        }
    }

    #[tokio::test]
    async fn browser_screencast_returns_before_the_upstream_stream_finishes() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let upstream = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") {
                let n = socket.read(&mut byte).await.unwrap();
                assert_ne!(n, 0, "upstream request ended before headers completed");
                request.push(byte[0]);
            }
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            let frame = b"event: status\ndata: {\"state\":\"no-browser\"}\n\n";
            socket
                .write_all(format!("{:x}\r\n", frame.len()).as_bytes())
                .await
                .unwrap();
            socket.write_all(frame).await.unwrap();
            socket.write_all(b"\r\n").await.unwrap();
            socket.flush().await.unwrap();
            let _ = started_tx.send(request);
            let _ = release_rx.await;
            socket.write_all(b"0\r\n\r\n").await.unwrap();
            socket.shutdown().await.unwrap();
        });

        let dist = tempfile::tempdir().unwrap();
        let mut state = auth_test_state();
        let state_mut = Arc::get_mut(&mut state).unwrap();
        state_mut.daemon_url = format!("http://{address}");
        state_mut.http = reqwest::Client::builder().no_proxy().build().unwrap();
        state_mut.observer_token_path = dist.path().join("absent-fixture-observer-token");
        let app = build_app(state, dist.path());
        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_address = proxy_listener.local_addr().unwrap();
        let proxy_server = tokio::spawn(async move {
            axum::serve(proxy_listener, app).await.unwrap();
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut response_task = tokio::spawn(async move {
            client
                .get(format!("http://{proxy_address}/v1/browser/screencast"))
                .header(reqwest::header::COOKIE, "ocean_session=test-session")
                .header(
                    reqwest::header::AUTHORIZATION,
                    "Bearer synthetic-client-token",
                )
                .send()
                .await
                .unwrap()
        });

        let upstream_request = tokio::time::timeout(std::time::Duration::from_secs(2), started_rx)
            .await
            .expect("daemon receives the request")
            .expect("upstream request capture remains available");
        let upstream_request = String::from_utf8_lossy(&upstream_request).to_ascii_lowercase();
        assert!(upstream_request.starts_with("get /v1/browser/screencast http/1.1"));
        assert!(!upstream_request.contains("cookie:"));
        assert!(!upstream_request.contains("authorization:"));

        let early_response =
            tokio::time::timeout(std::time::Duration::from_secs(2), &mut response_task).await;
        if early_response.is_err() {
            let _ = release_tx.send(());
            let _ = response_task.await;
            proxy_server.abort();
            let _ = proxy_server.await;
            let _ = upstream.await;
            panic!("the screencast proxy buffered until the daemon stream ended");
        }
        let mut response = early_response
            .unwrap()
            .expect("proxy request task succeeds");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/event-stream"
        );
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "no-cache, no-transform"
        );
        assert_eq!(response.headers()["x-accel-buffering"], "no");

        let first_frame =
            tokio::time::timeout(std::time::Duration::from_secs(2), response.chunk()).await;
        if first_frame.is_err() {
            let _ = release_tx.send(());
            proxy_server.abort();
            let _ = proxy_server.await;
            let _ = upstream.await;
            panic!("the screencast proxy did not stream a frame before upstream EOF");
        }
        let first_frame = first_frame
            .unwrap()
            .expect("proxy response body remains readable")
            .expect("upstream frame arrives before EOF");
        assert_eq!(
            first_frame.as_ref(),
            b"event: status\ndata: {\"state\":\"no-browser\"}\n\n"
        );

        release_tx.send(()).unwrap();
        assert_eq!(response.bytes().await.unwrap().as_ref(), b"");
        proxy_server.abort();
        let _ = proxy_server.await;
        upstream.await.unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn observer_token_reader_requires_mode_0600_regular_file() {
        let directory = tempfile::tempdir().expect("tempdir");
        let token_path = directory.path().join("observatory-token");
        std::fs::write(&token_path, "signed-token\n").expect("write token");
        std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o600))
            .expect("chmod");
        assert_eq!(
            read_observer_token(&token_path).expect("read token"),
            "signed-token"
        );

        std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o644))
            .expect("chmod unsafe");
        assert!(read_observer_token(&token_path).is_err());
    }

    fn auth_gate_test_router() -> Router {
        let state = auth_test_state();

        Router::new()
            .route("/", get(|| async { StatusCode::OK }))
            .route("/v1/agent/turns", post(|| async { StatusCode::OK }))
            .fallback(get(|| async { StatusCode::OK }))
            .layer(middleware::from_fn_with_state(
                state.clone(),
                session_auth_gate,
            ))
            .with_state(state)
    }

    fn request(path: &str) -> Request<Body> {
        Request::builder()
            .uri(path)
            .body(Body::empty())
            .expect("test request must be valid")
    }

    fn valid_basic_auth_header() -> String {
        let encoded = base64::engine::general_purpose::STANDARD.encode("ocean:surface");
        format!("Basic {encoded}")
    }

    #[tokio::test]
    async fn valid_credentials_ignore_origin_and_set_secure_session_cookie() {
        let dist = tempfile::tempdir().expect("temp dist");
        let resp = build_app(auth_test_state(), dist.path())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/login")
                    // Origin is transport metadata, not an authentication gate.
                    // A browser or tunnel may omit or rewrite it; valid
                    // credentials must still produce a normal session.
                    .header(header::ORIGIN, "https://unfamiliar-device.example")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from("username=ocean&password=surface"))
                    .expect("valid login request"),
            )
            .await
            .expect("router should respond");

        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(resp.headers().get(header::LOCATION).unwrap(), "/");
        let cookie = resp
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(cookie.starts_with("ocean_session="));
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("SameSite=Strict"));
        assert!(cookie.contains("Secure"));
    }

    #[tokio::test]
    async fn unauthenticated_navigation_redirects_to_login_without_basic_challenge() {
        let resp = auth_gate_test_router()
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header(header::ACCEPT, "text/html")
                    .body(Body::empty())
                    .expect("test request must be valid"),
            )
            .await
            .expect("router should respond");

        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(resp.headers().get(header::LOCATION).unwrap(), "/login");
        assert!(resp.headers().get(header::WWW_AUTHENTICATE).is_none());
    }

    #[tokio::test]
    async fn unauthenticated_api_gets_plain_401_without_basic_challenge() {
        let resp = auth_gate_test_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/agent/turns")
                    .body(Body::empty())
                    .expect("test request must be valid"),
            )
            .await
            .expect("router should respond");

        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert!(resp.headers().get(header::WWW_AUTHENTICATE).is_none());
    }

    #[tokio::test]
    async fn session_cookie_allows_authenticated_request() {
        let resp = auth_gate_test_router()
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header(header::COOKIE, "other=x; ocean_session=test-session")
                    .body(Body::empty())
                    .expect("test request must be valid"),
            )
            .await
            .expect("router should respond");

        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn basic_auth_allows_valid_credentials_for_root() {
        let resp = auth_gate_test_router()
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header(header::AUTHORIZATION, valid_basic_auth_header())
                    .body(Body::empty())
                    .expect("test request must be valid"),
            )
            .await
            .expect("router should respond");

        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn basic_auth_allows_static_pwa_assets_without_credentials() {
        let cases = [
            "/ocean-surface-ui-0123456789abcdef_bg.wasm",
            "/index-0123456789abcdef.js",
            "/tailwind-0123456789abcdef.css",
            "/manifest.webmanifest",
            "/sw.js",
            "/icon-192.png",
            "/brand/ocean-mark.svg",
            "/fonts/inter-var.woff2",
        ];
        let mut challenged = Vec::new();

        for path in cases {
            let resp = auth_gate_test_router()
                .oneshot(request(path))
                .await
                .expect("router should respond");

            if resp.status() != StatusCode::OK {
                challenged.push((path, resp.status()));
            }
        }

        assert!(
            challenged.is_empty(),
            "static PWA assets must bypass Basic auth; challenged responses: {challenged:?}"
        );
    }

    #[tokio::test]
    async fn wasm_response_gets_application_wasm_and_allows_compression() {
        let resp = wasm_test_router()
            .oneshot(
                Request::builder()
                    .uri("/ocean-surface-ui-abc123.wasm")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/wasm"
        );
        let cc = resp.headers().get(header::CACHE_CONTROL).unwrap();
        assert_eq!(cc, WASM_CACHE_CONTROL);
        // Compression must be ALLOWED: `no-transform` would forbid the CDN
        // from content-encoding the (large) module. SRI is disabled at build
        // time, so a transformed transfer can no longer abort the preload.
        assert!(!cc.to_str().unwrap().contains("no-transform"));
        assert!(cc.to_str().unwrap().contains("immutable"));
    }

    #[tokio::test]
    async fn non_wasm_response_is_left_untouched() {
        let resp = wasm_test_router()
            .oneshot(
                Request::builder()
                    .uri("/index.html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
        // Untouched: the layer must not rewrite non-wasm content types or add
        // the immutable cache policy to e.g. index.html.
        assert_eq!(
            resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/octet-stream"
        );
        assert!(resp.headers().get(header::CACHE_CONTROL).is_none());
    }

    #[test]
    fn sse_responses_carry_the_no_buffer_headers() {
        // These three headers are what kill the 15s Cloudflare buffering hang on
        // /v1/agent/events + /v1/events: stream content type, no-transform so the
        // CDN doesn't hold the stream to compress it, and the explicit
        // X-Accel-Buffering: no flush hint nginx/Cloudflare honor.
        let headers = sse_no_buffer_headers();
        assert_eq!(
            headers.get(axum::http::header::CONTENT_TYPE).unwrap(),
            "text/event-stream"
        );
        assert_eq!(
            headers.get(axum::http::header::CACHE_CONTROL).unwrap(),
            "no-cache, no-transform"
        );
        assert_eq!(
            headers.get("x-accel-buffering").unwrap(),
            "no",
            "X-Accel-Buffering: no must be present so Cloudflare flushes SSE headers at t=0"
        );
    }

    #[test]
    fn hashed_assets_are_immutable_but_shell_is_not() {
        // Content-hashed build artifacts → immutable.
        assert!(is_hashed_asset("/index-1a2b3c4d5e.js"));
        assert!(is_hashed_asset("/ocean-surface-ui-1a2b3c4d5e_bg.wasm"));
        assert!(is_hashed_asset("/style-deadbeef99.css"));
        assert!(is_hashed_asset("/assets/app-0123456789abcdef.js"));
        // Shell, worker, manifest, icons → NOT immutable (must revalidate).
        assert!(!is_hashed_asset("/sw.js"));
        assert!(!is_hashed_asset("/"));
        assert!(!is_hashed_asset("/index.html"));
        assert!(!is_hashed_asset("/manifest.webmanifest"));
        assert!(!is_hashed_asset("/icon-192.png"));
        // Too-short / non-hex tails are not treated as hashed.
        assert!(!is_hashed_asset("/vendor-lib.js"));
        assert!(!is_hashed_asset("/index-1a2b.js"));
    }

    #[test]
    fn call_place_proxy_path_matches_daemon_endpoint() {
        assert_eq!(CALL_PLACE_DAEMON_PATH, "/v1/calls/place");
    }

    #[test]
    fn livekit_token_proxy_path_preserves_room_id_as_single_segment() {
        assert_eq!(
            livekit_token_daemon_path("project:surface-demo"),
            "/v1/rooms/project%3Asurface-demo/livekit-token"
        );
        assert_eq!(
            livekit_token_daemon_path("project/surface demo"),
            "/v1/rooms/project%2Fsurface%20demo/livekit-token"
        );
    }

    #[test]
    fn path_segment_encoder_leaves_safe_url_bytes_unescaped() {
        assert_eq!(
            percent_encode_path_segment("abc-XYZ_123.~"),
            "abc-XYZ_123.~"
        );
    }

    #[test]
    fn config_payload_includes_surface_collaboration_defaults() {
        let state = AppState {
            http: reqwest::Client::new(),
            http_json: reqwest::Client::new(),
            voice_profile: "leo".to_string(),
            daemon_url: "http://127.0.0.1:4780".to_string(),
            default_livekit_room_id: "project/surface demo".to_string(),
            tldraw_sync_uri: Some("http://127.0.0.1:5858/connect".to_string()),
            maps_key: Some("maps".to_string()),
            maps_map_id: "DEMO_MAP_ID".to_string(),
            basic_auth: None,
            sign_in: SignIn::in_memory("test-session"),
            secure_cookie: false,
            observer_token_path: PathBuf::from("/not-used-in-config-tests"),
            operator_key_path: PathBuf::from("/not-used-operator-key"),
        };

        let payload = config_payload(&state);

        assert_eq!(payload["daemon_url"], "");
        assert_eq!(payload["has_auth"], true);
        assert_eq!(payload["livekit_room_id"], "project/surface demo");
        assert_eq!(
            payload["livekit_token_path"],
            "/v1/rooms/project%2Fsurface%20demo/livekit-token"
        );
        assert_eq!(payload["tldraw_sync_uri"], "http://127.0.0.1:5858/connect");
        assert_eq!(
            payload["surface"]["livekit_token_path"],
            "/v1/rooms/project%2Fsurface%20demo/livekit-token"
        );
    }

    // ── translate_stt_daemon_response unit tests ──

    #[test]
    fn translate_stt_success_extracts_text() {
        use super::translate_stt_daemon_response;
        use axum::http::StatusCode;
        let payload = serde_json::json!({"text": "hello world"});
        let resp = translate_stt_daemon_response(StatusCode::OK, &payload);
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[test]
    fn translate_stt_success_handles_missing_text() {
        use super::translate_stt_daemon_response;
        use axum::http::StatusCode;
        let payload = serde_json::json!({});
        let resp = translate_stt_daemon_response(StatusCode::OK, &payload);
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[test]
    fn translate_stt_daemon_error_json() {
        use super::translate_stt_daemon_response;
        use axum::http::StatusCode;
        let payload = serde_json::json!({"error": "credential unavailable"});
        let resp = translate_stt_daemon_response(StatusCode::SERVICE_UNAVAILABLE, &payload);
        // The proxy always returns 200 for handled errors to keep the client contract simple.
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[test]
    fn translate_stt_daemon_bad_gateway() {
        use super::translate_stt_daemon_response;
        use axum::http::StatusCode;
        let payload = serde_json::json!({"error": "upstream returned 500"});
        let resp = translate_stt_daemon_response(StatusCode::BAD_GATEWAY, &payload);
        assert_eq!(resp.status(), StatusCode::OK);
    }

    /// TASK-74: the CSP report sink must exist in the PRODUCTION router, must
    /// be reachable WITHOUT credentials (a browser posting a violation report
    /// does not carry the operator's basic auth), and must always answer 204
    /// so a browser never retries or surfaces an error. Drives `build_app`.
    #[tokio::test]
    async fn csp_report_endpoint_accepts_and_swallows() {
        let dist = tempfile::tempdir().expect("tempdir");
        let state = Arc::new(AppState {
            http: reqwest::Client::new(),
            http_json: reqwest::Client::new(),
            voice_profile: "leo".to_string(),
            daemon_url: "http://127.0.0.1:9".to_string(),
            default_livekit_room_id: "project:surface-test".to_string(),
            tldraw_sync_uri: None,
            maps_key: None,
            maps_map_id: "DEMO_MAP_ID".to_string(),
            // Auth ON: a violation report must still land, otherwise the
            // report-only policy silently collects nothing in production.
            basic_auth: Some(("u".to_string(), "p".to_string())),
            sign_in: SignIn::in_memory("test-session"),
            secure_cookie: false,
            observer_token_path: PathBuf::from("/not-used"),
            operator_key_path: PathBuf::from("/not-used-operator-key"),
        });
        let app = build_app(state, dist.path());

        // Legacy envelope, no credentials.
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/csp-report")
                    .header(header::CONTENT_TYPE, "application/csp-report")
                    .body(Body::from(
                        r#"{"csp-report":{"effective-directive":"script-src","blocked-uri":"inline","document-uri":"https://x/"}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::NO_CONTENT,
            "violation reports must be accepted without auth",
        );

        // Garbage body must not 500 — a browser must never see an error here.
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/csp-report")
                    .body(Body::from("not json at all"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    }

    /// TASK-73: the credential comparison must not short-circuit. This proves
    /// the SEMANTICS (right answer for every shape, including length
    /// mismatches and empty inputs) rather than attempting to time it —
    /// a timing assertion in a unit test would be flaky theatre.
    #[test]
    fn constant_time_eq_matches_equality_semantics() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"hunter2", b"hunter2"));
        assert!(!constant_time_eq(b"hunter2", b"hunter3"));
        assert!(
            !constant_time_eq(b"hunter2", b"hunter2x"),
            "length mismatch"
        );
        assert!(!constant_time_eq(b"", b"x"));
        assert!(!constant_time_eq(b"x", b""));
        // Differing in the FIRST byte and in the LAST byte must both be false;
        // a short-circuiting implementation gets these right too, but a broken
        // masking implementation (e.g. `&` instead of `|=`) would not.
        assert!(!constant_time_eq(b"aaaa", b"baaa"));
        assert!(!constant_time_eq(b"aaaa", b"aaab"));
    }

    /// TASK-73: error bodies must not narrate internal topology. The audit
    /// found 502s echoing the daemon's bind address and a 503 echoing the
    /// FULL filesystem path of the observer-token file.
    #[tokio::test]
    async fn daemon_unreachable_body_is_opaque() {
        let dist = tempfile::tempdir().expect("tempdir");
        let state = Arc::new(AppState {
            http: reqwest::Client::new(),
            http_json: reqwest::Client::new(),
            voice_profile: "leo".to_string(),
            // Closed port → the forward fails and we see the real error body.
            daemon_url: "http://127.0.0.1:9".to_string(),
            default_livekit_room_id: "project:surface-test".to_string(),
            tldraw_sync_uri: None,
            maps_key: None,
            maps_map_id: "DEMO_MAP_ID".to_string(),
            basic_auth: None,
            sign_in: SignIn::in_memory("test-session"),
            secure_cookie: false,
            observer_token_path: PathBuf::from("/not-used"),
            operator_key_path: PathBuf::from("/not-used-operator-key"),
        });
        let app = build_app(state, dist.path());

        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/permissions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .expect("read body");
        let text = String::from_utf8_lossy(&body);
        assert_eq!(text, "daemon unreachable");
        assert!(
            !text.contains("127.0.0.1") && !text.contains(':') && !text.contains("http"),
            "error body must not disclose the upstream address: {text}",
        );
    }

    /// TASK-83: every use of the UNTIMED client must be a genuine SSE tail.
    ///
    /// TASK-73 split the clients so a wedged daemon could not hang buffered
    /// forwards forever — but three buffered handlers (stt, tts, observatory
    /// snapshot/replay) were left on the untimed client, so the bug it
    /// claimed to close stayed open for them. The inverse mistake is worse:
    /// moving an SSE tail onto the timed client would SEVER live event
    /// streams mid-session.
    ///
    /// This pins the classification itself. Each untimed use must sit in a
    /// handler that hands its response to `sse_stream_response`; a new
    /// buffered forward on `state.http` fails here rather than shipping.
    #[test]
    fn untimed_client_is_used_only_by_streaming_handlers() {
        let src = include_str!("main.rs").replace("\r\n", "\n");
        // Needle assembled at runtime so it cannot match this test's own text.
        let untimed = format!("state.{}{}", "http", ".");
        let streaming_handlers = [
            "async fn proxy_rooms_persistent",
            "async fn proxy_browser_screencast",
            "async fn proxy_event_stream",
            "async fn proxy_events",
            "async fn proxy_observatory",
        ];

        // Collect the handler each untimed use falls inside.
        let mut offenders = Vec::new();
        for (idx, _) in src.match_indices(untimed.as_str()) {
            let before = &src[..idx];
            let handler = streaming_handlers
                .iter()
                .filter_map(|h| before.rfind(h).map(|pos| (pos, *h)))
                .max_by_key(|(pos, _)| *pos);
            // Also find the nearest preceding fn of ANY kind, so a use inside
            // a non-streaming fn is not attributed to an earlier streaming one.
            let nearest_fn = before.rfind("\nasync fn ").max(before.rfind("\nfn "));
            match (handler, nearest_fn) {
                (Some((hpos, _)), Some(fpos)) if hpos >= fpos => {}
                _ => {
                    let line = before.matches('\n').count() + 1;
                    offenders.push(line);
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "untimed client used outside a streaming handler at line(s) {offenders:?} — \
             a buffered forward there hangs forever on a wedged daemon (TASK-83). \
             Use state.http_json, or add the handler above if it truly streams.",
        );

        // And the observatory handler must pick its client by route shape,
        // since it serves both an SSE tail and buffered routes.
        assert!(
            src.contains("let is_stream = path.ends_with(\"/events\");"),
            "observatory must branch on route shape before choosing a client",
        );
    }

    /// TASK-82: the guard must catch dot segments in BOTH raw and encoded
    /// form, because the upstream `url` crate decodes before collapsing. It
    /// must NOT over-reject legitimate ids that merely contain dots, and it
    /// must treat double-encoding the way upstream does (one decode pass), so
    /// `%252e` stays the literal text `%2e` and is not a dot segment.
    #[test]
    fn dot_segment_guard_sees_through_percent_encoding() {
        // Raw.
        assert!(has_dot_segment("/a/../b"));
        assert!(has_dot_segment("/a/./b"));
        // Encoded — the case that shipped a live bypass.
        assert!(has_dot_segment("/a/%2e%2e/b"));
        assert!(has_dot_segment("/a/%2E%2E/b"));
        assert!(has_dot_segment("/a/%2e/b"));
        // Mixed raw/encoded within one segment.
        assert!(has_dot_segment("/a/.%2e/b"));
        assert!(has_dot_segment("/a/%2e./b"));
        // Legitimate ids must survive — a guard that breaks the feature is
        // not a fix.
        assert!(!has_dot_segment("/v1/rooms/persistent/room.v2/events"));
        assert!(!has_dot_segment("/v1/rooms/persistent/..config/events"));
        assert!(!has_dot_segment("/v1/rooms/persistent/a.b.c"));
        assert!(!has_dot_segment("/v1/agent/sessions"));
        // Double-encoded decodes to the literal "%2e", not a dot segment —
        // matching what the upstream url crate does with one decode pass.
        assert!(!has_dot_segment("/a/%252e%252e/b"));
        // Malformed escapes are preserved literally, never silently dropped
        // into something that looks safe.
        assert_eq!(decode_segment("%zz"), "%zz");
        assert_eq!(decode_segment("%2"), "%2");
        assert_eq!(decode_segment("%2e"), ".");
    }

    /// TASK-72: security headers must reach real document responses through
    /// the PRODUCTION router, and must NOT be pasted onto proxied API/SSE
    /// responses. Drives `build_app` so a middleware that gets dropped from
    /// the layer stack fails this test.
    #[tokio::test]
    async fn security_headers_cover_documents_and_skip_api() {
        let dist = tempfile::tempdir().expect("tempdir");
        std::fs::write(dist.path().join("index.html"), "<!doctype html>ok").expect("write shell");
        let state = Arc::new(AppState {
            http: reqwest::Client::new(),
            http_json: reqwest::Client::new(),
            voice_profile: "leo".to_string(),
            daemon_url: "http://127.0.0.1:9".to_string(),
            default_livekit_room_id: "project:surface-test".to_string(),
            tldraw_sync_uri: None,
            maps_key: None,
            maps_map_id: "DEMO_MAP_ID".to_string(),
            basic_auth: None,
            sign_in: SignIn::in_memory("test-session"),
            secure_cookie: false,
            observer_token_path: PathBuf::from("/not-used"),
            operator_key_path: PathBuf::from("/not-used-operator-key"),
        });
        let app = build_app(state, dist.path());

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/index.html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let h = resp.headers();
        assert_eq!(
            h.get(header::X_CONTENT_TYPE_OPTIONS)
                .map(|v| v.to_str().unwrap()),
            Some("nosniff"),
        );
        assert_eq!(
            h.get(header::REFERRER_POLICY).map(|v| v.to_str().unwrap()),
            Some("no-referrer"),
        );
        let csp = h
            .get(header::CONTENT_SECURITY_POLICY)
            .expect("enforced CSP present")
            .to_str()
            .unwrap();
        assert!(
            csp.contains("frame-ancestors 'none'") && csp.contains("object-src 'none'"),
            "enforced CSP must carry the break-proof directives: {csp}",
        );
        assert!(
            !csp.contains("script-src"),
            "script-src must NOT be enforced while the shell has inline scripts — \
             it belongs in report-only until nonces land: {csp}",
        );
        assert!(
            h.get("content-security-policy-report-only").is_some(),
            "the aspirational policy must ship report-only so violations surface",
        );

        // A proxied API response must be left alone (JSON/SSE carry their own
        // headers; a document CSP there is meaningless and risks clobbering).
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/permissions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        assert!(
            resp.headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .is_none(),
            "API responses must not be decorated with a document CSP",
        );
    }

    /// TASK-71: dot segments in a wildcard forwarder's tail must be refused
    /// BEFORE the upstream URL is built, because `reqwest`'s `Url::parse`
    /// collapses them and would reach a daemon route this proxy never exposed.
    ///
    /// Drives the PRODUCTION router (`build_app`), not `has_dot_segment` alone:
    /// a helper-only test would pass even if a forwarder forgot to call it.
    /// The discriminator is 400-vs-502 — a refused traversal returns 400
    /// WITHOUT contacting the daemon, while a legitimate path reaches the
    /// forwarder and fails at the closed port with 502. A 502 on a traversal
    /// would mean the guard was bypassed and the request went upstream.
    #[tokio::test]
    async fn dot_segments_are_refused_before_reaching_the_daemon() {
        let dist = tempfile::tempdir().expect("tempdir");
        let state = Arc::new(AppState {
            http: reqwest::Client::new(),
            http_json: reqwest::Client::new(),
            voice_profile: "leo".to_string(),
            // Closed port: a request that gets past the guard fails fast as
            // 502, which is exactly how we detect a bypass.
            daemon_url: "http://127.0.0.1:9".to_string(),
            default_livekit_room_id: "project:surface-test".to_string(),
            tldraw_sync_uri: None,
            maps_key: None,
            maps_map_id: "DEMO_MAP_ID".to_string(),
            basic_auth: None,
            sign_in: SignIn::in_memory("test-session"),
            secure_cookie: false,
            observer_token_path: PathBuf::from("/not-used"),
            operator_key_path: PathBuf::from("/not-used-operator-key"),
        });
        let app = build_app(state, dist.path());

        // Both probe-confirmed attack shapes, raw and percent-encoded. The
        // encoded form matters because axum's Path extractor decodes before
        // the handler sees it, so `%2e%2e` arrives as `..`.
        // TASK-82: the encoded forms are the ones that BYPASSED the first
        // version of this guard. The original probe matrix tested raw dots on
        // rooms and encoded dots on longhouse — never encoded-on-rooms — and
        // that exact gap shipped a live bypass (confirmed in production:
        // %2e%2e reached the daemon with 200 while `..` returned 400).
        // Every combination of {raw, encoded, mixed-case} x {both forwarders}
        // is enumerated here so the matrix cannot be partial again.
        for uri in [
            // rooms — raw
            "/v1/rooms/persistent/../../../v1/agent/turns",
            "/v1/rooms/persistent/./events",
            // rooms — encoded (the shipped bypass)
            "/v1/rooms/persistent/%2e%2e/%2e%2e/%2e%2e/v1/agent/turns",
            "/v1/rooms/persistent/%2E%2E/v1/agent/turns",
            "/v1/rooms/persistent/%2e/events",
            // longhouse — raw and encoded
            "/v1/longhouse/../../v1/agent/sessions",
            "/v1/longhouse/%2e%2e/%2e%2e/v1/agent/sessions",
            "/v1/longhouse/%2E%2E/v1/agent/sessions",
        ] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::BAD_REQUEST,
                "traversal must be refused at the proxy, never forwarded: {uri}",
            );
        }

        // Control: a legitimate room path still reaches the forwarder, proving
        // the guard rejects dot segments specifically rather than blanket-
        // failing the route (which would pass the assertions above vacuously).
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/rooms/persistent/room.v2")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_GATEWAY,
            "a legitimate path (incl. dots inside a segment) must still route",
        );
    }

    /// GET /v1/rooms/inbox and /v1/rooms/changes reach a forwarder (502 at the closed
    /// daemon port) instead of the ServeDir fallback's 404, and the inbox
    /// route does not swallow the LiveKit route of a call room id `inbox`.
    #[tokio::test]
    async fn rooms_inbox_routes_through_production_router() {
        let dist = tempfile::tempdir().expect("tempdir");
        let state = Arc::new(AppState {
            http: reqwest::Client::new(),
            http_json: reqwest::Client::new(),
            voice_profile: "leo".to_string(),
            daemon_url: "http://127.0.0.1:9".to_string(),
            default_livekit_room_id: "project:surface-test".to_string(),
            tldraw_sync_uri: None,
            maps_key: None,
            maps_map_id: "DEMO_MAP_ID".to_string(),
            basic_auth: None,
            sign_in: SignIn::in_memory("test-session"),
            secure_cookie: false,
            observer_token_path: PathBuf::from("/not-used"),
            operator_key_path: PathBuf::from("/not-used-operator-key"),
        });
        let app = build_app(state, dist.path());

        for (method, uri) in [
            ("GET", "/v1/rooms/inbox?limit=50"),
            ("GET", "/v1/rooms/changes"),
            ("GET", "/v1/rooms/persistent/inbox"),
        ] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::BAD_GATEWAY, "{method} {uri}");
        }
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/rooms/inbox/livekit-token")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_GATEWAY,
            "a call room id `inbox` must still reach the LiveKit forwarder"
        );
    }

    /// GET /v1/permissions must NOT fall through to ServeDir → 404 — proven
    /// against the PRODUCTION router (`build_app`), not a synthetic one:
    /// deleting the real route flips this test's 502 into the fallback 404.
    /// The mock daemon URL points at a closed port, so reaching the forward
    /// handler yields BAD_GATEWAY — distinct from both the fallback and a
    /// working daemon, which is exactly the routing proof.
    #[tokio::test]
    async fn permissions_snapshot_routes_through_production_router() {
        let dist = tempfile::tempdir().expect("tempdir");
        let state = Arc::new(AppState {
            http: reqwest::Client::new(),
            http_json: reqwest::Client::new(),
            voice_profile: "leo".to_string(),
            // Closed port: instant connection refusal, never a real daemon.
            daemon_url: "http://127.0.0.1:9".to_string(),
            default_livekit_room_id: "project:surface-test".to_string(),
            tldraw_sync_uri: None,
            maps_key: None,
            maps_map_id: "DEMO_MAP_ID".to_string(),
            basic_auth: None,
            sign_in: SignIn::in_memory("test-session"),
            secure_cookie: false,
            observer_token_path: PathBuf::from("/not-used"),
            operator_key_path: PathBuf::from("/not-used-operator-key"),
        });
        let app = build_app(state, dist.path());

        // The production route must catch the path: handler reached → 502
        // (daemon unreachable), NOT the ServeDir fallback's 404.
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/permissions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);

        // An unregistered sibling path proves the fallback is still 404, so
        // the assertion above genuinely distinguishes routed from fallthrough.
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/permissions-nonexistent")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }
}
