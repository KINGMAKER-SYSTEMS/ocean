//! Host bridge — the ONLY module in the surface that knows the Tauri shell
//! exists. Panels and the palette call these typed wrappers; on non-Tauri
//! hosts every call degrades to `None`/`false`/no-op so the same bundle runs
//! unchanged in the browser PWA and the Chrome extension.
//!
//! Contract (frozen — see docs/OCEAN_DESKTOP_NORTH_STAR.md "Host bridge"):
//! signatures do not change. Nothing outside this module and its private JS
//! adapter may reference
//! `__TAURI_INTERNALS__` or `@tauri-apps` APIs.
//!
//! ## Interop mechanism
//!
//! We talk to Tauri 2 through `window.__TAURI_INTERNALS__` (the same global
//! the daemon uses for `running_as_tauri()` detection). This path is always
//! present in a Tauri webview and requires **no** `tauri.conf.json` change —
//! no `withGlobalTauri`, no CSP relaxation, no extra plugin. Every call is
//! gated on `running_in_tauri()`; on any other host the functions return
//! their documented fallback values.
//!
//! * `__TAURI_INTERNALS__.invoke(cmd, args?)` — typed command invocations.
//!   Args are a JS object whose keys match the Rust `#[tauri::command]`
//!   parameter names. The returned promise resolves to the command's `Ok`
//!   value (already deserialised by Tauri's IPC layer).
//! * `__TAURI_INTERNALS__.transformCallback(handler)` plus
//!   `plugin:event|listen` — subscribes to shell-emitted events by IPC callback
//!   id. Scoped listeners unregister the callback and invoke plugin unlisten;
//!   existing app-lifetime subscribers retain their subscription.
//!
//! Serialisation between the JS values Tauri hands us and the Rust structs
//! (`PathEvent`, `RepoState`, `CommitInfo`) uses a `JSON.stringify` →
//! `serde_json::from_str` round-trip. That is slightly wasteful but
//! self-contained — no extra crate dependency like `serde-wasm-bindgen`.

use std::sync::atomic::{AtomicU64, Ordering};

use js_sys::{Array, Function, Object, Promise, Reflect};
use serde::Deserialize;
use wasm_bindgen::{closure::Closure, JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Notification, NotificationOptions, NotificationPermission};

// ── types (frozen) ──────────────────────────────────────────────────────

/// One filesystem change surfaced by the shell watcher (`path-changed`).
/// `kind` is `created` | `modified` | `removed` (renames arrive as a
/// create+remove pair — see `ocean-tauri/src/lib.rs`).
#[derive(Clone, Debug, Default, Deserialize)]
pub struct PathEvent {
    pub path: String,
    pub kind: String,
    #[serde(default)]
    pub owner: Option<String>,
}

/// A recent commit in the session repo, read natively by the shell.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct CommitInfo {
    pub id_short: String,
    pub summary: String,
    pub author: String,
    pub when_epoch: i64,
}

/// Local repo state read natively by the shell (git2 over the working copy —
/// local file reading, NOT a provider call). GH-API depth (PRs, CI) arrives
/// later via daemon tools and extends this struct additively.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct RepoState {
    pub branch: String,
    pub ahead: usize,
    pub behind: usize,
    pub dirty: usize,
    pub staged: usize,
    pub commits: Vec<CommitInfo>,
}

// ── public API ──────────────────────────────────────────────────────────

/// True inside the Tauri shell (WKWebView/WebView2). Wraps the daemon
/// module's detection so callers have one import point.
pub fn running_in_tauri() -> bool {
    crate::daemon::running_as_tauri()
}
/// How a rendered anchor's raw `href` should be handled inside the native
/// shell, decided *before* any `prevent_default`. The three arms are mutually
/// exclusive and cover every href the Markdown renderer can emit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinkTarget {
    /// An externally-openable scheme on the native allowlist (`http`, `https`,
    /// `mailto`, `tel`). Intercept the click and hand it to the OS opener.
    External,
    /// A fragment (`#…`) or relative reference. Leave the click untouched so
    /// the WebView performs its normal in-document / same-origin navigation.
    Internal,
    /// Anything else — a dangerous or unsupported scheme (`javascript:`,
    /// `data:`, …), a protocol-relative URL (`//host/…`), or an href carrying
    /// control characters / surrounding whitespace. Swallow the click so the
    /// WebView neither navigates nor executes it, but never invoke the opener.
    Blocked,
}

/// True when `href` begins with an RFC 3986 scheme (`ALPHA *( ALPHA / DIGIT /
/// "+" / "-" / "." ) ":"`). Used to tell a dangerous scheme apart from a
/// relative reference: a colon that follows a `/` (e.g. `foo/bar:baz`) is a
/// path character, not a scheme delimiter, so such hrefs are *not* schemes.
fn has_scheme(href: &str) -> bool {
    let Some(colon) = href.find(':') else {
        return false;
    };
    let scheme = &href[..colon];
    let mut chars = scheme.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// Classify a raw anchor `href` into a [`LinkTarget`] — a pure function so the
/// routing decision is testable without a DOM.
///
/// Ordering matters: control-character / whitespace rejection runs first (it
/// mirrors the native `allowed_external_url` boundary so a hostile href can
/// neither reach the opener nor the WebView), then fragment and
/// protocol-relative are decided before scheme sniffing.
///
/// **Protocol-relative ruling (`//host/path`):** deliberately [`Blocked`],
/// not treated as external. Two reasons: (1) the native allowlist requires an
/// explicit `http(s)://` prefix, so forwarding `//host/…` to the opener would
/// only ever produce a guaranteed rejection; (2) Ocean's Markdown renderer
/// never emits scheme-relative URLs, so any that appear are untrusted. Blocking
/// satisfies the contract requirement that they never "fall through by
/// accident" to WebView navigation.
///
/// [`Blocked`]: LinkTarget::Blocked
fn classify_link_target(href: &str) -> LinkTarget {
    // Surrounding whitespace or any control character: never safe to act on.
    if href.trim() != href || href.chars().any(char::is_control) {
        return LinkTarget::Blocked;
    }
    if href.starts_with('#') {
        return LinkTarget::Internal;
    }
    // Protocol-relative (`//host/path`) — decided before the relative-path
    // fall-through so it can't be mistaken for a root-relative `/path`.
    if href.starts_with("//") {
        return LinkTarget::Blocked;
    }
    let lower = href.to_ascii_lowercase();
    if lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
    {
        return LinkTarget::External;
    }
    // A remaining scheme (javascript:, data:, ftp:, …) is unsupported and
    // unsafe to navigate; everything else is a relative reference.
    if has_scheme(href) {
        LinkTarget::Blocked
    } else {
        LinkTarget::Internal
    }
}

/// Hand an `http(s)` URL to the OS default browser from the native shell.
/// `false` off-Tauri (the caller opens its own tab there), for any URL the
/// link classifier would not treat as external, and when the shell refuses.
pub async fn open_external_url(url: &str) -> bool {
    if !running_in_tauri() || classify_link_target(url) != LinkTarget::External {
        return false;
    }
    let args = Object::new();
    if Reflect::set(&args, &JsValue::from_str("url"), &JsValue::from_str(url)).is_err() {
        return false;
    }
    match tauri_invoke("open_external_url", &args).await {
        Ok(_) => true,
        Err(err) => {
            log::warn!("native opener: open_external_url rejected: {err:?}");
            false
        }
    }
}

/// Intercept a rendered Markdown link inside the native shell and hand it to
/// the OS default browser. WKWebView does not reliably honor `target="_blank"`
/// for these dynamically injected anchors — but only *external* links are
/// intercepted: fragment (`#…`) and relative hrefs are classified before any
/// `prevent_default` and left to the WebView so in-document and same-origin
/// navigation keep working. Browser/PWA hosts keep their normal anchor
/// behavior because this handler is a no-op outside Tauri.
pub fn open_external_link_click(event: web_sys::MouseEvent) {
    if !running_in_tauri()
        || event.button() != 0
        || event.meta_key()
        || event.ctrl_key()
        || event.shift_key()
        || event.alt_key()
    {
        return;
    }

    let Some(target) = event.target() else { return };
    let Ok(element) = target.dyn_into::<web_sys::Element>() else {
        return;
    };
    let Ok(Some(anchor)) = element.closest("a[href]") else {
        return;
    };
    let Some(url) = anchor.get_attribute("href") else {
        return;
    };

    match classify_link_target(&url) {
        // Fragment / relative: do not touch the event — the WebView navigates.
        LinkTarget::Internal => {}
        // Dangerous or unsupported href: block navigation, never open it.
        LinkTarget::Blocked => event.prevent_default(),
        LinkTarget::External => {
            event.prevent_default();
            wasm_bindgen_futures::spawn_local(async move {
                let args = Object::new();
                let _ = Reflect::set(&args, &JsValue::from_str("url"), &JsValue::from_str(&url));
                if let Err(err) = tauri_invoke("open_external_url", &args).await {
                    // Quiet log seam (mirrors the native watcher failure path):
                    // a rejected opener is surfaced here, never dropped silently.
                    log::warn!("native opener: open_external_url rejected for {url}: {err:?}");
                }
            });
        }
    }
}

/// Native folder picker; cancellation and unavailable capability return None.
pub async fn pick_folder() -> Option<String> {
    if !running_in_tauri() {
        return None;
    }
    tauri_invoke("pick_folder", &JsValue::NULL)
        .await
        .ok()?
        .as_string()
}

/// A Files watch owns a distinct native lease, scoped there by window identity.
/// Dropping a late admission only releases that lease, never a newer root's
/// lease, a canonical alias in another window, or the legacy Repo watcher.
pub struct PathWatch {
    owner: String,
    paths: Vec<String>,
    root: String,
}

impl PathWatch {
    /// Translate canonical native events back to the pane's requested alias.
    pub fn event_path(&self, event: &PathEvent) -> Option<String> {
        translate_watch_event(&self.root, self.paths.first()?, &self.owner, event)
    }
}

fn translate_watch_event(
    root: &str,
    canonical: &str,
    owner: &str,
    event: &PathEvent,
) -> Option<String> {
    if event.owner.as_deref() != Some(owner) {
        return None;
    }
    let relative = event.path.strip_prefix(canonical.trim_end_matches('/'))?;
    if !relative.is_empty() && !relative.starts_with('/') {
        return None;
    }
    Some(format!("{}{relative}", root.trim_end_matches('/')))
}

#[cfg(test)]
mod workspace_watch_tests {
    use super::*;
    #[test]
    fn workspace_watch_event_requires_owner_and_maps_canonical_alias() {
        let mut event = PathEvent {
            path: "/canonical/root/file".into(),
            kind: "modified".into(),
            owner: Some("new-a".into()),
        };
        assert_eq!(
            translate_watch_event("/alias/", "/canonical/root", "new-a", &event).as_deref(),
            Some("/alias/file")
        );
        assert_eq!(
            translate_watch_event("/alias", "/canonical/root", "old-a", &event),
            None
        );
        event.path = "/canonical/root-other/file".into();
        assert_eq!(
            translate_watch_event("/alias", "/canonical/root", "new-a", &event),
            None
        );
        event.owner = None; // legacy Repo notifications never impersonate Files
        assert_eq!(
            translate_watch_event("/alias", "/canonical/root", "new-a", &event),
            None
        );
    }
}

impl Drop for PathWatch {
    fn drop(&mut self) {
        let args = watch_args(&self.paths, Some(&self.owner));
        wasm_bindgen_futures::spawn_local(async move {
            if tauri_invoke("unwatch_paths", &args).await.is_err() {
                log::warn!("native watcher: lease release rejected");
            }
        });
    }
}

fn watch_args(paths: &[String], owner: Option<&str>) -> Object {
    let args = Object::new();
    let arr = Array::new();
    for path in paths {
        arr.push(&JsValue::from_str(path));
    }
    let _ = Reflect::set(&args, &JsValue::from_str("paths"), &arr);
    if let Some(owner) = owner {
        let _ = Reflect::set(
            &args,
            &JsValue::from_str("owner"),
            &JsValue::from_str(owner),
        );
    }
    args
}

pub async fn watch_workspace_root(path: &str) -> Option<PathWatch> {
    if !running_in_tauri() {
        return None;
    }
    static NEXT_WATCH: AtomicU64 = AtomicU64::new(0);
    // Random prefix survives a webview reload, whose monotonic counter restarts.
    let owner = format!(
        "files-{}-{}",
        js_sys::Math::random(),
        NEXT_WATCH.fetch_add(1, Ordering::Relaxed)
    );
    // Capture the native page epoch before admission. A queued old-page call
    // cannot re-create its watcher after native reload cleanup.
    let generation = tauri_invoke("workspace_watch_generation", &JsValue::NULL)
        .await
        .ok()?;
    let args = watch_args(&[path.to_owned()], Some(&owner));
    let _ = Reflect::set(&args, &JsValue::from_str("generation"), &generation);
    let report = jsval_to::<WatchReport>(&tauri_invoke("watch_paths", &args).await.ok()?);
    if report.watched.is_empty() {
        return None;
    }
    Some(PathWatch {
        owner,
        paths: report.watched,
        root: path.to_owned(),
    })
}

/// Component-owned path listener. Late registration after cleanup immediately
/// unregisters itself; its callback cannot reach disposed reactive signals.
pub fn subscribe_path_changed(cb: impl Fn(PathEvent) + 'static) -> impl FnOnce() + Send + Sync {
    use std::{
        cell::RefCell,
        rc::Rc,
        sync::{atomic::AtomicBool, Arc},
    };
    let alive = Arc::new(AtomicBool::new(true));
    let listener = Rc::new(RefCell::new(None));
    if running_in_tauri() {
        let alive = alive.clone();
        let listener = listener.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let callback_alive = alive.clone();
            let registered = tauri_listen_scoped("path-changed", move |payload| {
                if callback_alive.load(Ordering::Relaxed) {
                    cb(jsval_to::<PathEvent>(&payload));
                }
            })
            .await;
            if alive.load(Ordering::Relaxed) {
                *listener.borrow_mut() = registered;
            }
        });
    }
    let listener = send_wrapper::SendWrapper::new(listener);
    move || {
        alive.store(false, Ordering::Relaxed);
        listener.borrow_mut().take();
    }
}

/// One requested path the native watcher could not admit, mirroring the
/// shell's `WatchFailure`. `error` is a human-readable canonicalize/create/
/// watch reason; it is surfaced only through a quiet `log::warn!`, never as UI
/// chrome.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct WatchFailure {
    pub path: String,
    pub error: String,
}

/// Wire shape of the shell's `watch_paths` outcome (`WatchOutcome`): the
/// canonical keys now watched, plus the per-path admission failures.
#[derive(Clone, Debug, Default, Deserialize)]
struct WatchReport {
    #[serde(default)]
    watched: Vec<String>,
    #[serde(default)]
    failed: Vec<WatchFailure>,
}

/// Classified result of a [`watch_paths`] admission call, so callers react
/// without re-deriving it from raw vectors. `Zero` is the case worth a quiet
/// status: at least one path was requested and none could be watched.
#[derive(Clone, Debug, PartialEq)]
pub enum WatchAdmission {
    /// Not a Tauri host — native watching is a browser no-op.
    Unsupported,
    /// Every requested path is being watched (also the empty-request no-op).
    Full,
    /// Some paths are watched; `failed` could not be admitted.
    Partial { failed: Vec<WatchFailure> },
    /// No requested path could be watched; `failed` lists why.
    Zero { failed: Vec<WatchFailure> },
}

impl WatchAdmission {
    /// Classify a decoded shell report. Full when nothing failed (including the
    /// empty-request no-op); Zero when everything failed; Partial otherwise.
    fn classify(report: WatchReport) -> Self {
        if report.failed.is_empty() {
            WatchAdmission::Full
        } else if report.watched.is_empty() {
            WatchAdmission::Zero {
                failed: report.failed,
            }
        } else {
            WatchAdmission::Partial {
                failed: report.failed,
            }
        }
    }
}

/// Start recursive watchers on `paths`; events arrive via `on_path_changed`.
/// Each path is admitted independently by the shell, so one missing or stale
/// entry no longer aborts the batch. Returns a [`WatchAdmission`] classifying
/// the outcome; the zero-watchable case is also surfaced through a quiet
/// `log::warn!` (no UI chrome). [`WatchAdmission::Unsupported`] on non-Tauri
/// hosts, where native watching is a no-op.
pub async fn watch_paths(paths: &[String]) -> WatchAdmission {
    if !running_in_tauri() {
        return WatchAdmission::Unsupported;
    }
    let args = Object::new();
    let arr = Array::new();
    for p in paths {
        arr.push(&JsValue::from_str(p));
    }
    let _ = Reflect::set(&args, &JsValue::from_str("paths"), &arr);

    let report = match tauri_invoke("watch_paths", &args).await {
        Ok(val) => jsval_to::<WatchReport>(&val),
        Err(_) => {
            log::warn!("native watcher: watch_paths invoke rejected");
            return WatchAdmission::Zero { failed: Vec::new() };
        }
    };

    let admission = WatchAdmission::classify(report);
    if let WatchAdmission::Zero { failed } = &admission {
        log::warn!(
            "native watcher: none of {} requested path(s) could be watched ({} failed)",
            paths.len(),
            failed.len(),
        );
    }
    admission
}

/// Subscribe to shell `path-changed` events. No-op on non-Tauri hosts.
/// Multiple subscribers are allowed; callbacks run on the main thread.
pub fn on_path_changed(cb: impl Fn(PathEvent) + 'static) {
    if !running_in_tauri() {
        return;
    }
    wasm_bindgen_futures::spawn_local(tauri_listen("path-changed", move |payload| {
        let event = jsval_to::<PathEvent>(&payload);
        cb(event);
    }));
}

/// Subscribe to shell `menu-command` events, fired when the user picks an item
/// from the native app-menu "Commands" submenu. The payload is the command id
/// string (e.g. `"toggle-files"`); the handler routes it to
/// `CommandRegistry::run`. No-op on non-Tauri hosts — the browser PWA and the
/// extension have no native menubar, so there is nothing to listen for. As with
/// `on_path_changed`, multiple subscribers are allowed and callbacks run on the
/// main thread.
pub fn on_menu_command(handler: impl Fn(String) + 'static) {
    if !running_in_tauri() {
        return;
    }
    wasm_bindgen_futures::spawn_local(tauri_listen("menu-command", move |payload| {
        let id = jsval_to::<String>(&payload);
        handler(id);
    }));
}

/// Tell the Tauri shell the webview has attached its `menu-command` listener,
/// so native app-menu selections should stop being queued and any that fired
/// pre-attach replayed. Called once from the app-menu Effect in app.rs,
/// strictly after `on_menu_command` registers its subscriber — both IPCs
/// share the webview's single FIFO channel, so the subscriber lands before
/// the shell drains. No-op on non-Tauri hosts — the replay buffer only
/// exists behind the shell.
pub async fn notify_ui_ready() {
    if !running_in_tauri() {
        return;
    }
    let _ = tauri_invoke("ui_ready", &JsValue::NULL).await;
}

/// Subscribe to shell `deep-link` events, then acknowledge readiness so the
/// shell can replay URLs received during cold start. Registration and the
/// acknowledgement use the webview's FIFO IPC channel, ensuring the listener
/// exists before replay begins. No-op outside Tauri.
pub fn on_deep_link(handler: impl Fn(String) + 'static) {
    if !running_in_tauri() {
        return;
    }
    wasm_bindgen_futures::spawn_local(async move {
        tauri_listen("deep-link", move |payload| {
            let url = jsval_to::<String>(&payload);
            handler(url);
        })
        .await;
        let _ = tauri_invoke("deep_link_ready", &JsValue::NULL).await;
    });
}

/// Read local repo state for the repo containing `root`. `None` on non-Tauri
/// hosts or when `root` is not inside a git repository.
pub async fn repo_state(root: &str) -> Option<RepoState> {
    if !running_in_tauri() {
        return None;
    }
    let args = Object::new();
    let _ = Reflect::set(&args, &JsValue::from_str("root"), &JsValue::from_str(root));
    match tauri_invoke("repo_state", &args).await {
        Ok(val) if val.is_null() || val.is_undefined() => None,
        Ok(val) => jsval_to::<RepoState>(&val).into(),
        Err(_) => None,
    }
}

/// Show a desktop notification. On the Tauri shell the notification plugin
/// polyfills `window.Notification` (its `init()` overwrites the global so the
/// standard Web API routes through the OS notification center — the same
/// path the plugin's own guest bindings take); in the browser PWA and the
/// extension the same call IS the standard Web Notifications API. One
/// implementation serves both hosts: we request permission on the first call
/// (while it is still `"default"`), then post the notification once granted.
/// Any failure (no window, denied/withheld permission, constructor throw)
/// degrades to a silent no-op so a notification hiccup can never break the
/// turn-completion flow that calls this.
pub async fn notify(title: &str, body: &str) {
    // Defensive: if the host exposes no `window.Notification` at all (shell
    // plugin failed to init, or an embedder without the API), drop the
    // notification instead of throwing through wasm-bindgen.
    let Some(win) = web_sys::window() else { return };
    if !Reflect::has(&win, &JsValue::from_str("Notification")).unwrap_or(false) {
        return;
    }
    // `permission()` reads the polyfilled `window.Notification.permission` on
    // Tauri and the standard permission state on the web.
    if Notification::permission() == NotificationPermission::Default {
        if let Ok(promise) = Notification::request_permission() {
            let _ = JsFuture::from(promise).await;
        }
    }
    if Notification::permission() != NotificationPermission::Granted {
        return;
    }
    let options = NotificationOptions::new();
    options.set_body(body);
    let _ = Notification::new_with_options(title, &options);
}

/// Set the dock/taskbar badge count. `Some(n)` displays `n` on the macOS dock
/// icon (the shell's `set_badge` command maps to `Window::set_badge_count`);
/// `None` clears it. No-op on non-Tauri hosts — browsers expose no portable
/// badge API, so the count is simply dropped.
pub async fn set_badge(count: Option<i64>) {
    if !running_in_tauri() {
        return;
    }
    let args = Object::new();
    // `i64` has no exact JS-number mapping; badge counts are tiny integers,
    // so an f64 round-trips exactly and Tauri deserialises it back to
    // `Option<i64>`. `None` is sent as `null` so the command clears the badge.
    let count_val = match count {
        Some(n) => JsValue::from_f64(n as f64),
        None => JsValue::NULL,
    };
    let _ = Reflect::set(&args, &JsValue::from_str("count"), &count_val);
    let _ = tauri_invoke("set_badge", &args).await;
}

// ── daemon supervision (Tauri shell only) ────────────────────────────────
//
// The Tauri shell owns the ocean-daemon lifecycle. These wrappers expose the
// four supervision commands + the `daemon-status` event stream. Every call
// degrades on non-Tauri hosts: `None`/`false`/no-op, so the browser PWA and
// the Chrome extension (which talk to an already-running daemon) are
// unaffected.

/// Shell-reported daemon supervision state, mirroring the Tauri side's
/// `DaemonStatusDto`. `state` is one of `running` | `stopped` | `starting` |
/// `unreachable`; `pid` is the spawned child's pid when the shell owns the
/// process, else `None` (an external daemon it can reach but didn't start).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct DaemonStatus {
    pub state: String,
    #[serde(default)]
    pub pid: Option<u32>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct StartupModel {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct DaemonSetup {
    pub models: Vec<StartupModel>,
    pub selected: Option<String>,
    pub needs_model: bool,
}

pub async fn daemon_setup() -> Result<Option<DaemonSetup>, String> {
    if !running_in_tauri() {
        return Ok(None);
    }
    let value = tauri_invoke("daemon_setup", &Object::new())
        .await
        .map_err(|error| {
            error
                .as_string()
                .unwrap_or_else(|| "Couldn't load Ocean setup.".into())
        })?;
    consent_decode(&value).map(Some)
}

pub async fn daemon_start_with_model(model: Option<String>) -> Result<(), String> {
    if !running_in_tauri() {
        return Err("Open Ocean in the desktop app.".into());
    }
    let args = Object::new();
    if let Some(model) = model {
        let _ = Reflect::set(
            &args,
            &JsValue::from_str("initialModel"),
            &JsValue::from_str(&model),
        );
    }
    tauri_invoke("daemon_start", &args)
        .await
        .map(|_| ())
        .map_err(|error| {
            error
                .as_string()
                .unwrap_or_else(|| "Couldn't start Ocean.".into())
        })
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct AccountLogin {
    pub provider: String,
    pub attempt_id: String,
    pub state: String,
}
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ProviderAccount {
    pub provider: String,
    pub status: String,
    pub login: Option<AccountLogin>,
}
#[derive(Clone, Debug, Deserialize)]
pub struct AccountReply {
    pub providers: Option<Vec<ProviderAccount>>,
    pub login: Option<AccountLogin>,
    pub browser_opened: Option<bool>,
}

pub async fn provider_accounts(
    action: &str,
    provider: Option<&str>,
    attempt: Option<&str>,
) -> Result<AccountReply, String> {
    if !running_in_tauri() {
        return Err("accounts_unavailable".into());
    }
    let args = Object::new();
    for (key, value) in [
        ("action", Some(action)),
        ("provider", provider),
        ("attemptId", attempt),
    ] {
        if let Some(value) = value {
            let _ = Reflect::set(&args, &key.into(), &value.into());
        }
    }
    let value = tauri_invoke("provider_accounts", &args)
        .await
        .map_err(|error| {
            error
                .as_string()
                .unwrap_or_else(|| "account_request_failed".into())
        })?;
    consent_decode(&value)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct TeamConnection {
    pub origin: Option<String>,
    pub configured: bool,
    pub restart_required: bool,
    pub can_initialize: bool,
}

pub async fn team_connection(origin: Option<&str>) -> Result<TeamConnection, String> {
    if !running_in_tauri() {
        return Err("team_setup_unavailable".into());
    }
    let args = Object::new();
    let action = if origin.is_some() { "save" } else { "read" };
    let _ = Reflect::set(&args, &"action".into(), &action.into());
    if let Some(origin) = origin {
        let _ = Reflect::set(&args, &"origin".into(), &origin.into());
    }
    let value = tauri_invoke("team_connection", &args)
        .await
        .map_err(|error| {
            error
                .as_string()
                .unwrap_or_else(|| "team_request_failed".into())
        })?;
    consent_decode(&value)
}

/// Current daemon supervision state (cached from the shell's background
/// poller). `None` on non-Tauri hosts — the browser/extension never supervise
/// a daemon, so there is no shell state to report.
pub async fn daemon_status() -> Option<DaemonStatus> {
    if !running_in_tauri() {
        return None;
    }
    match tauri_invoke("daemon_status", &JsValue::NULL).await {
        Ok(val) if !val.is_null() && !val.is_undefined() => Some(jsval_to::<DaemonStatus>(&val)),
        _ => None,
    }
}

/// Start the ocean-daemon the shell supervises. The binary is resolved
/// shell-side from `OCEAN_DAEMON_BIN` → PATH; TASK-78 removed the
/// caller-supplied override because this seam is reachable from the webview
/// and the argument reached `ProcessCommand::spawn` on the native side. On
/// Tauri, spawning onto an already-served port is a graceful no-op (the shell
/// never launches a second daemon). Returns `false` on non-Tauri hosts or if
/// the invoke rejects.
pub async fn daemon_start() -> bool {
    if !running_in_tauri() {
        return false;
    }
    tauri_invoke("daemon_start", &Object::new()).await.is_ok()
}

/// Stop the daemon the shell owns. Never affects an external daemon the shell
/// didn't spawn. Returns `false` on non-Tauri hosts.
#[allow(dead_code)] // host-seam symmetry with daemon_start/daemon_restart; no surface affordance wires stop yet
pub async fn daemon_stop() -> bool {
    if !running_in_tauri() {
        return false;
    }
    tauri_invoke("daemon_stop", &JsValue::NULL).await.is_ok()
}

/// Restart the shell-owned daemon (stop + start). Binary resolved shell-side
/// (TASK-78: no caller-supplied override). Returns `false` on non-Tauri hosts.
pub async fn daemon_restart() -> bool {
    if !running_in_tauri() {
        return false;
    }
    tauri_invoke("daemon_restart", &Object::new()).await.is_ok()
}

/// Subscribe to shell `daemon-status` events (emitted on change only). No-op
/// on non-Tauri hosts. The callback receives the latest [`DaemonStatus`];
/// multiple subscribers are allowed.
pub fn on_daemon_status(cb: impl Fn(DaemonStatus) + 'static) {
    if !running_in_tauri() {
        return;
    }
    wasm_bindgen_futures::spawn_local(tauri_listen("daemon-status", move |payload| {
        let status = jsval_to::<DaemonStatus>(&payload);
        cb(status);
    }));
}

// ── open_externally (B0: Open Externally) ───────────────────────────────

/// Open a file with the OS default application (Tauri only).
/// Returns `false` on non-Tauri hosts (no-op).
///
/// * `root` — session workspace root, used by the shell to gate path escape.
/// * `path` — absolute path of the file to open.
pub async fn open_externally(root: &str, path: &str) -> bool {
    if !running_in_tauri() {
        return false;
    }
    let args = Object::new();
    if Reflect::set(&args, &JsValue::from_str("root"), &JsValue::from_str(root)).is_err()
        || Reflect::set(&args, &JsValue::from_str("path"), &JsValue::from_str(path)).is_err()
    {
        return false;
    }
    tauri_invoke("open_file", &args).await.is_ok()
}

// ── Room owner mutations (Tauri shell only) ─────────────────────────────

/// The daemon's reply to an owner mutation the native shell sent.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct OwnerMutationReply {
    pub status: u16,
    #[serde(default)]
    pub body: String,
}

/// Send one of the three Room owner mutations (`kind`: `rename_owner`,
/// `run_permission`, `agent_settings`) through the native shell, which reads
/// the daemon's operator key on the Rust side and attaches it (operator
/// decision 2026-10-08). The page never sees the key and never picks the
/// method, path or headers. `None` off Tauri; `Some(Err)` when the shell
/// refused the request or could not reach the daemon.
pub async fn room_owner_mutation(
    kind: &str,
    room: Option<&str>,
    target: Option<&str>,
    body: &str,
) -> Option<Result<OwnerMutationReply, String>> {
    if !running_in_tauri() {
        return None;
    }
    let opt = |v: Option<&str>| v.map_or(JsValue::NULL, JsValue::from_str);
    let args = Object::new();
    for (name, value) in [
        ("kind", JsValue::from_str(kind)),
        ("room", opt(room)),
        ("target", opt(target)),
        ("body", JsValue::from_str(body)),
    ] {
        if Reflect::set(&args, &JsValue::from_str(name), &value).is_err() {
            return Some(Err("owner mutation arguments".into()));
        }
    }
    Some(match tauri_invoke("room_owner_mutation", &args).await {
        Ok(val) => Ok(jsval_to::<OwnerMutationReply>(&val)),
        Err(err) => Err(err
            .as_string()
            .unwrap_or_else(|| "owner mutation failed".into())),
    })
}

/// Send one of the five coding-plan routes (`kind`: `list`, `login_start`,
/// `login_poll`, `login_cancel`, `logout`; web identity M3) through the
/// native shell, which reads the daemon's operator key on the Rust side and
/// attaches it, as for the owner mutations above. The page never sees the
/// key and never picks the method, path or headers. `None` off Tauri;
/// `Some(Err)` when the shell refused the request or could not reach the
/// daemon.
pub async fn coding_plan_request(
    kind: &str,
    provider: Option<&str>,
    attempt: Option<&str>,
) -> Option<Result<OwnerMutationReply, String>> {
    if !running_in_tauri() {
        return None;
    }
    let opt = |v: Option<&str>| v.map_or(JsValue::NULL, JsValue::from_str);
    let args = Object::new();
    for (name, value) in [
        ("kind", JsValue::from_str(kind)),
        ("provider", opt(provider)),
        ("attempt", opt(attempt)),
    ] {
        if Reflect::set(&args, &JsValue::from_str(name), &value).is_err() {
            return Some(Err("coding plan arguments".into()));
        }
    }
    Some(match tauri_invoke("coding_plan_request", &args).await {
        Ok(val) => Ok(jsval_to::<OwnerMutationReply>(&val)),
        Err(err) => Err(err
            .as_string()
            .unwrap_or_else(|| "coding plan request failed".into())),
    })
}

// ── Room agent consent (native broker, ocean-private #65) ───────────────

/// Native-frozen Room agent consent preview. The shell fetched it from the
/// daemon itself; `consent_id` is an opaque handle to that frozen state, and
/// the page can never supply the digest it authorizes.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct RoomConsentPreview {
    pub consent_id: String,
    pub room: String,
    pub package_id: String,
    pub agent_member_id: String,
    pub owner_member_id: String,
    pub display_name: String,
    pub definition_digest: String,
    #[serde(default)]
    pub definition_revision: Option<String>,
    #[serde(default)]
    pub requested_capabilities: Vec<String>,
    /// `authorize` | `reauthorize`.
    pub mode: String,
    #[serde(default)]
    pub binding_status: Option<String>,
    /// The activation the shell froze: the daemon default (`explicit_only`)
    /// for a new authorization, the binding's current policy for a
    /// reauthorization. The sheet pre-selects it (`rooms::ConsentActivation`).
    #[serde(default)]
    pub activation_policy: Option<String>,
    #[serde(default)]
    pub expires_in_ms: u64,
}

/// Outcome of one native consent decision. `state` is `applied` |
/// `declined` | `refused` | `unknown`; `unknown` means the acknowledgement
/// was lost and is never retried automatically.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct RoomConsentOutcome {
    pub state: String,
    #[serde(default)]
    pub status: Option<u16>,
    #[serde(default)]
    pub code: Option<String>,
}

/// True when this host can broker native Room agent consent. Browser and
/// extension hosts have no operator credential custody, so consent controls
/// stay absent there rather than emulated.
pub fn room_consent_supported() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        running_in_tauri()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        false
    }
}

fn consent_args(pairs: &[(&str, &str)]) -> Object {
    let args = Object::new();
    for (key, value) in pairs {
        let _ = Reflect::set(&args, &JsValue::from_str(key), &JsValue::from_str(value));
    }
    args
}

fn consent_decode<T: serde::de::DeserializeOwned>(val: &JsValue) -> Result<T, String> {
    let json = js_sys::JSON::stringify(val)
        .ok()
        .and_then(|s| s.as_string())
        .ok_or_else(|| "invalid_reply".to_string())?;
    serde_json::from_str(&json).map_err(|_| "invalid_reply".to_string())
}

fn consent_error(err: JsValue) -> String {
    err.as_string()
        .filter(|code| code.len() <= 64)
        .unwrap_or_else(|| "consent_unavailable".to_string())
}

/// Ask the shell to fetch and freeze the authoritative preview for
/// `package_id` in `room`. `None` off-Tauri.
pub async fn room_consent_preview(
    room: &str,
    package_id: &str,
) -> Option<Result<RoomConsentPreview, String>> {
    if !room_consent_supported() {
        return None;
    }
    let args = consent_args(&[("room", room), ("packageId", package_id)]);
    Some(match tauri_invoke("room_consent_preview", &args).await {
        Ok(val) => consent_decode(&val),
        Err(err) => Err(consent_error(err)),
    })
}

/// Run the native confirmation for a frozen consent and, only if confirmed,
/// send the digest-guarded authorize/reauthorize. `activation_policy` is the
/// sheet's choice by exact wire name (`rooms::ConsentActivation::wire`); the
/// shell maps it onto its own closed set, shows it in the dialog and refuses
/// anything else unsent. `None` off-Tauri.
pub async fn room_consent_authorize(
    consent_id: &str,
    activation_policy: &str,
) -> Option<Result<RoomConsentOutcome, String>> {
    if !room_consent_supported() {
        return None;
    }
    let args = consent_args(&[
        ("consentId", consent_id),
        ("activationPolicy", activation_policy),
    ]);
    Some(match tauri_invoke("room_consent_authorize", &args).await {
        Ok(val) => consent_decode(&val),
        Err(err) => Err(consent_error(err)),
    })
}

/// Drop one frozen consent, or all of them (`None`) on navigation. The
/// receipt confirms native invalidation, not reversal of an already-sent
/// request. `None` off-Tauri; callers must not discard native errors.
pub async fn room_consent_cancel(consent_id: Option<&str>) -> Option<Result<(), String>> {
    if !room_consent_supported() {
        return None;
    }
    let args = Object::new();
    let value = consent_id.map_or(JsValue::NULL, JsValue::from_str);
    let _ = Reflect::set(&args, &JsValue::from_str("consentId"), &value);
    Some(match tauri_invoke("room_consent_cancel", &args).await {
        Ok(value) => consent_decode::<()>(&value),
        Err(error) => Err(consent_error(error)),
    })
}

/// Bootstrap `package_id` into the Local `room` as this daemon's owner's
/// agent and return the frozen consent preview (same projection as
/// [`room_consent_preview`]). The shell reads the owner from `GET /v1/me`
/// itself; the page never names it. Creates no binding. `None` off-Tauri,
/// where the page keeps the plain participant add.
pub async fn room_agent_bootstrap(
    room: &str,
    package_id: &str,
) -> Option<Result<RoomConsentPreview, String>> {
    if !room_consent_supported() {
        return None;
    }
    let args = consent_args(&[("room", room), ("packageId", package_id)]);
    Some(match tauri_invoke("room_agent_bootstrap", &args).await {
        Ok(val) => consent_decode(&val),
        Err(err) => Err(consent_error(err)),
    })
}

/// Natively confirm, then revoke an own agent's Room binding. `None`
/// off-Tauri.
pub async fn room_agent_revoke(
    room: &str,
    agent_member_id: &str,
    display_name: &str,
) -> Option<Result<RoomConsentOutcome, String>> {
    if !room_consent_supported() {
        return None;
    }
    let args = consent_args(&[
        ("room", room),
        ("agentMemberId", agent_member_id),
        ("displayName", display_name),
    ]);
    Some(match tauri_invoke("room_agent_revoke", &args).await {
        Ok(val) => consent_decode(&val),
        Err(err) => Err(consent_error(err)),
    })
}

// ── internals ───────────────────────────────────────────────────────────

/// Fixed native Room target information; peer address and key paths never
/// enter the webview. `None` means the direct client was not configured.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct DirectRoomInfo {
    pub room: String,
    pub member: String,
    pub authority_id: String,
    pub generation: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct DirectRoomEvent {
    pub stream_id: String,
    pub kind: String,
    #[serde(default)]
    pub bytes: Vec<u8>,
}

pub(crate) async fn room_direct_info() -> Result<Option<DirectRoomInfo>, String> {
    if !running_in_tauri() {
        return Ok(None);
    }
    let value = tauri_invoke("room_direct_info", &Object::new())
        .await
        .map_err(|_| "direct room configuration unavailable".to_string())?;
    let json = js_sys::JSON::stringify(&value)
        .map_err(|_| "direct room configuration invalid".to_string())?
        .as_string()
        .ok_or_else(|| "direct room configuration invalid".to_string())?;
    let info: Option<DirectRoomInfo> =
        serde_json::from_str(&json).map_err(|_| "direct room configuration invalid".to_string())?;
    if info.as_ref().is_some_and(|info| {
        info.room.is_empty()
            || info.member.is_empty()
            || info.authority_id.len() != 64
            || !info
                .authority_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || info.generation > 9_007_199_254_740_991
    }) {
        return Err("direct room configuration invalid".to_string());
    }
    Ok(info)
}

pub(crate) async fn room_direct_request(request: serde_json::Value) -> Result<Vec<u8>, String> {
    let request = js_sys::JSON::parse(&request.to_string())
        .map_err(|_| "direct room request invalid".to_string())?;
    let args = Object::new();
    Reflect::set(&args, &"request".into(), &request)
        .map_err(|_| "direct room request invalid".to_string())?;
    let value = tauri_invoke("room_direct_request", &args)
        .await
        .map_err(|_| "direct room outcome unknown".to_string())?;
    let json = js_sys::JSON::stringify(&value)
        .map_err(|_| "direct room response invalid".to_string())?
        .as_string()
        .ok_or_else(|| "direct room response invalid".to_string())?;
    serde_json::from_str(&json).map_err(|_| "direct room response invalid".to_string())
}

pub(crate) async fn room_direct_listen<F>(handler: F) -> Option<NativeSubscription>
where
    F: Fn(DirectRoomEvent) + 'static,
{
    let callback = Closure::wrap(Box::new(move |payload: JsValue| {
        if let Ok(json) = js_sys::JSON::stringify(&payload) {
            if let Some(json) = json.as_string() {
                if let Ok(event) = serde_json::from_str::<DirectRoomEvent>(&json) {
                    handler(event);
                }
            }
        }
    }) as Box<dyn Fn(JsValue)>);
    let promise =
        listen_native_event_ready("room-direct-events", callback.as_ref().unchecked_ref()).ok()?;
    let dispose: Function = JsFuture::from(promise).await.ok()?.dyn_into().ok()?;
    Some(NativeSubscription {
        dispose,
        _callback: callback,
    })
}

pub(crate) async fn room_direct_events_start(
    stream_id: &str,
    after_seq: Option<u64>,
    generation: u64,
) -> Result<(), String> {
    if after_seq.is_some_and(|value| value > 9_007_199_254_740_991) {
        return Err("direct room sequence exceeds native IPC precision".into());
    }
    let args = Object::new();
    if generation > 9_007_199_254_740_991 {
        return Err("direct room generation exceeds native IPC precision".into());
    }
    Reflect::set(
        &args,
        &"generation".into(),
        &JsValue::from_f64(generation as f64),
    )
    .map_err(|_| "direct room stream invalid".to_string())?;
    Reflect::set(&args, &"streamId".into(), &stream_id.into())
        .map_err(|_| "direct room stream invalid".to_string())?;
    let after = after_seq.map_or(JsValue::NULL, |value| JsValue::from_f64(value as f64));
    Reflect::set(&args, &"afterSeq".into(), &after)
        .map_err(|_| "direct room stream invalid".to_string())?;
    tauri_invoke("room_direct_events_start", &args)
        .await
        .map(|_| ())
        .map_err(|_| "direct room stream unavailable".to_string())
}

pub(crate) async fn room_direct_events_cancel(stream_id: &str) {
    let args = Object::new();
    let _ = Reflect::set(&args, &"streamId".into(), &stream_id.into());
    let _ = tauri_invoke("room_direct_events_cancel", &args).await;
}

/// Low-level: call `__TAURI_INTERNALS__.invoke(cmd, args)` and await the
/// returned promise.  On the JS side the promise resolves to the command's
/// `Ok` payload (already JSON-deserialised by Tauri's IPC layer) or rejects
/// with the error string.
async fn tauri_invoke(cmd: &str, args: &JsValue) -> Result<JsValue, JsValue> {
    let window = web_sys::window().ok_or_else(|| JsValue::from_str("no window"))?;
    let internals = Reflect::get(&window, &JsValue::from_str("__TAURI_INTERNALS__"))?;
    let invoke_val = Reflect::get(&internals, &JsValue::from_str("invoke"))?;
    let invoke_fn: Function = invoke_val
        .dyn_into()
        .map_err(|_| JsValue::from_str("invoke is not a function"))?;

    let call_args = Array::new();
    call_args.push(&JsValue::from_str(cmd));
    call_args.push(args);

    let result = Reflect::apply(&invoke_fn, &internals, &call_args)?;
    JsFuture::from(Promise::from(result)).await
}

/// Preserve the existing app-lifetime subscription contract on the same Tauri
/// event plugin primitive used by component-owned subscriptions.
async fn tauri_listen<F>(event_name: &str, handler: F)
where
    F: Fn(JsValue) + 'static,
{
    if let Some(listener) = tauri_listen_scoped(event_name, handler).await {
        std::mem::forget(listener); // preserve existing app-lifetime subscribers
    }
}

#[wasm_bindgen::prelude::wasm_bindgen(module = "/src/host/native_events.mjs")]
extern "C" {
    #[wasm_bindgen::prelude::wasm_bindgen(catch, js_name = listenNativeEvent)]
    fn listen_native_event(event: &str, handler: &Function) -> Result<Function, JsValue>;
    #[wasm_bindgen::prelude::wasm_bindgen(catch, js_name = listenNativeEventReady)]
    fn listen_native_event_ready(event: &str, handler: &Function) -> Result<Promise, JsValue>;
}

pub(crate) struct NativeSubscription {
    dispose: Function,
    _callback: Closure<dyn Fn(JsValue)>,
}

impl Drop for NativeSubscription {
    fn drop(&mut self) {
        // Cancel synchronously before dropping the Rust callback. The bridge
        // also retires a native listener whose admission resolves after this.
        let _ = self.dispose.call0(&JsValue::NULL);
    }
}

async fn tauri_listen_scoped<F>(event_name: &str, handler: F) -> Option<NativeSubscription>
where
    F: Fn(JsValue) + 'static,
{
    let callback = Closure::wrap(Box::new(handler) as Box<dyn Fn(JsValue)>);
    let dispose = listen_native_event(event_name, callback.as_ref().unchecked_ref()).ok()?;
    Some(NativeSubscription {
        dispose,
        _callback: callback,
    })
}

/// Round-trip a JsValue through JSON to a Rust `Deserialize` type.
fn jsval_to<T: serde::de::DeserializeOwned + Default>(val: &JsValue) -> T {
    let json = js_sys::JSON::stringify(val).unwrap_or_default();
    let s = json.as_string().unwrap_or_default();
    // Use a default on parse failure so a single malformed payload
    // doesn't poison the subscriber callback chain.
    serde_json::from_str(&s).unwrap_or_else(|_| serde_json::from_str("null").unwrap_or_default())
}

#[cfg(test)]
mod link_target_tests {
    use super::{classify_link_target, LinkTarget};

    #[test]
    fn fragment_is_internal() {
        // In-document anchor: must fall through to WebView navigation.
        assert_eq!(classify_link_target("#section"), LinkTarget::Internal);
        assert_eq!(classify_link_target("#"), LinkTarget::Internal);
    }

    #[test]
    fn relative_paths_are_internal() {
        for href in [
            "/projects/ocean",
            "docs/readme.md",
            "./sibling",
            "../parent",
            "?tab=events",
            "path/to:file", // colon after a slash is a path char, not a scheme
        ] {
            assert_eq!(
                classify_link_target(href),
                LinkTarget::Internal,
                "{href} should be Internal",
            );
        }
    }

    #[test]
    fn https_and_http_are_external() {
        assert_eq!(
            classify_link_target("https://www.tiktok.com/@creator"),
            LinkTarget::External,
        );
        assert_eq!(
            classify_link_target("http://localhost:8790"),
            LinkTarget::External,
        );
        // Scheme match is case-insensitive, mirroring the native allowlist.
        assert_eq!(
            classify_link_target("HTTPS://Example.com"),
            LinkTarget::External,
        );
    }

    #[test]
    fn mailto_is_external() {
        assert_eq!(
            classify_link_target("mailto:creator@example.com"),
            LinkTarget::External,
        );
    }

    #[test]
    fn tel_is_external() {
        assert_eq!(
            classify_link_target("tel:+15551234567"),
            LinkTarget::External,
        );
    }

    #[test]
    fn dangerous_schemes_are_blocked() {
        for href in [
            "javascript:alert(1)",
            "data:text/html,boom",
            "ftp://host/file",
            "vbscript:msgbox",
        ] {
            assert_eq!(
                classify_link_target(href),
                LinkTarget::Blocked,
                "{href} should be Blocked",
            );
        }
    }

    #[test]
    fn protocol_relative_is_blocked() {
        // Deliberate ruling: `//host/path` is rejected, never forwarded to the
        // opener and never allowed to fall through to WebView navigation.
        assert_eq!(
            classify_link_target("//evil.example.com/path"),
            LinkTarget::Blocked,
        );
        assert_eq!(classify_link_target("//"), LinkTarget::Blocked);
    }

    #[test]
    fn control_chars_and_whitespace_are_blocked() {
        // Matches the native `allowed_external_url` rejection so an obfuscated
        // href can neither reach the opener nor the WebView.
        assert_eq!(
            classify_link_target(" https://example.com"),
            LinkTarget::Blocked,
        );
        assert_eq!(
            classify_link_target("https://example.com\n"),
            LinkTarget::Blocked,
        );
        assert_eq!(
            classify_link_target("https://exa\tmple.com"),
            LinkTarget::Blocked,
        );
        assert_eq!(
            classify_link_target("javascript:\u{0000}alert(1)"),
            LinkTarget::Blocked,
        );
    }
}

#[cfg(test)]
mod watch_admission_tests {
    use super::*;

    fn failure(path: &str) -> WatchFailure {
        WatchFailure {
            path: path.into(),
            error: "boom".into(),
        }
    }

    #[test]
    fn empty_report_is_full() {
        // Empty request (or all-duplicate) => nothing failed => Full no-op.
        assert_eq!(
            WatchAdmission::classify(WatchReport::default()),
            WatchAdmission::Full
        );
    }

    #[test]
    fn all_watched_is_full() {
        let report = WatchReport {
            watched: vec!["/a".into(), "/b".into()],
            failed: vec![],
        };
        assert_eq!(WatchAdmission::classify(report), WatchAdmission::Full);
    }

    #[test]
    fn mixed_batch_is_partial() {
        let report = WatchReport {
            watched: vec!["/a".into()],
            failed: vec![failure("/missing")],
        };
        assert_eq!(
            WatchAdmission::classify(report),
            WatchAdmission::Partial {
                failed: vec![failure("/missing")]
            }
        );
    }

    #[test]
    fn all_failed_is_zero() {
        let report = WatchReport {
            watched: vec![],
            failed: vec![failure("/x"), failure("/y")],
        };
        assert_eq!(
            WatchAdmission::classify(report),
            WatchAdmission::Zero {
                failed: vec![failure("/x"), failure("/y")]
            }
        );
    }

    #[test]
    fn report_decodes_from_shell_json() {
        // Guards the wire contract with the shell's `WatchOutcome`.
        let json = r#"{"watched":["/private/tmp/a"],"failed":[{"path":"/nope","error":"/nope: not found"}]}"#;
        let report: WatchReport = serde_json::from_str(json).unwrap();
        assert_eq!(report.watched, vec!["/private/tmp/a".to_string()]);
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].path, "/nope");
        assert_eq!(report.failed[0].error, "/nope: not found");
        assert_eq!(
            WatchAdmission::classify(report),
            WatchAdmission::Partial {
                failed: vec![WatchFailure {
                    path: "/nope".into(),
                    error: "/nope: not found".into(),
                }]
            }
        );
    }
}
