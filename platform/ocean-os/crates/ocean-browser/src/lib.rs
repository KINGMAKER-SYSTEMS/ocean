//! Legacy typed async handle to a Chrome instance over the DevTools Protocol.
//!
//! **Quarantine:** this crate is the legacy Chromium backend and is scheduled
//! for replacement by the OceanWebKit browser host. Apart from the pure page
//! scripts and checks in [`perception`], the parts of a page read in [`reading`]
//! and the key names in [`keys`], it compiles to an inert stub unless the
//! default-off `legacy-chromium` feature is enabled (via
//! `ocean-daemon --features legacy-chromium`); without it, no chromiumoxide
//! enters the build graph.

#[cfg(feature = "legacy-chromium")]
pub mod downloads;
pub mod error;
#[cfg(feature = "legacy-chromium")]
mod files;
#[cfg(feature = "legacy-chromium")]
mod frames;
pub mod keys;
#[cfg(feature = "legacy-chromium")]
pub mod launch;
#[cfg(all(
    feature = "legacy-chromium",
    any(target_os = "linux", target_os = "macos")
))]
mod leftovers;
#[cfg(feature = "legacy-chromium")]
pub mod netcap;
pub mod perception;
#[cfg(feature = "legacy-chromium")]
mod process;
pub mod reading;
#[cfg(feature = "legacy-chromium")]
pub mod shell;

#[cfg(feature = "legacy-chromium")]
pub use downloads::{Download, DownloadList, DownloadState};
pub use error::BrowserError;
#[cfg(feature = "legacy-chromium")]
pub use files::{chat_folder, remove_files_before, remove_old_files};
#[cfg(feature = "legacy-chromium")]
pub use launch::{launch, prepare_isolated_profile, LaunchConfig, LaunchedChrome, PrivateDir};
#[cfg(all(
    feature = "legacy-chromium",
    any(target_os = "linux", target_os = "macos")
))]
pub use leftovers::remove_leftovers;
#[cfg(feature = "legacy-chromium")]
pub use netcap::{Body, CapturedRequest, CapturedRequests, RequestState, StartedCapture};
pub use perception::{read_budget, ElementRef, PageRead, ReadBudget, Screenshot};
pub use reading::ReadRequest;
#[cfg(feature = "legacy-chromium")]
pub use shell::{BrowserContext, TabId, TabInfo};

/// Re-exported result alias used across the crate.
#[cfg(feature = "legacy-chromium")]
pub type Result<T> = std::result::Result<T, BrowserError>;

#[cfg(feature = "legacy-chromium")]
use std::collections::{HashMap, HashSet};
#[cfg(feature = "legacy-chromium")]
use std::sync::{Arc, PoisonError};

#[cfg(feature = "legacy-chromium")]
use chromiumoxide::cdp::browser_protocol::emulation::SetFocusEmulationEnabledParams as PretendFocus;
#[cfg(feature = "legacy-chromium")]
use chromiumoxide::cdp::browser_protocol::input::{
    DispatchKeyEventParams as KeyEvent, DispatchKeyEventType as KeyEventType,
};
#[cfg(feature = "legacy-chromium")]
use chromiumoxide::layout::Point;
#[cfg(feature = "legacy-chromium")]
use chromiumoxide::page::Page;
#[cfg(feature = "legacy-chromium")]
use downloads::Place;
#[cfg(feature = "legacy-chromium")]
use futures::FutureExt;
#[cfg(feature = "legacy-chromium")]
use tokio::sync::Mutex;

/// How much of an address is shown. Some carry whole documents.
#[cfg(feature = "legacy-chromium")]
pub(crate) const MAX_URL_CHARS: usize = 2_000;

/// Shared, cloneable handle to one Chrome + its active page. Cloning shares the
/// same underlying browser (Arc). The active page is mutexed because tools may
/// be called concurrently within a turn.
#[cfg(feature = "legacy-chromium")]
#[derive(Clone)]
pub struct BrowserHandle {
    chrome: Arc<LaunchedChrome>,
    page: Arc<Mutex<Option<Page>>>,
    /// Set on a handle for one tab, see [`Self::tab`]: it never takes another.
    one_tab: bool,
    /// The network capture, once `start_netcap` was called.
    netcap: Arc<Mutex<Option<netcap::Capture>>>,
    /// `None` once closed.
    downloads: Arc<Mutex<Option<downloads::Downloads>>>,
    /// The last reading of each tab, by the tab's id. The agent can go on with it.
    readings: Arc<Mutex<HashMap<String, Arc<reading::Reading>>>>,
    /// The tabs this handle was the driver of, by id.
    driven: Arc<std::sync::Mutex<HashSet<String>>>,
    /// Held while the mouse or the keyboard is used.
    input: Arc<Mutex<()>>,
}

#[cfg(feature = "legacy-chromium")]
impl BrowserHandle {
    pub async fn launch(cfg: LaunchConfig) -> Result<Self> {
        Self::from_chrome(launch(&cfg).await?, Place::Chrome).await
    }

    /// Launch a fresh Chrome on its own private profile (one per session). It puts
    /// the files that it downloads into `files`, see [`chat_folder`]; without one
    /// Chrome decides. See [`launch::launch_isolated`].
    pub async fn launch_isolated(
        cfg: LaunchConfig,
        temp_root: Option<std::path::PathBuf>,
        seed_profile: Option<std::path::PathBuf>,
        files: Option<std::path::PathBuf>,
    ) -> Result<Self> {
        let chrome = launch::launch_isolated(
            &cfg,
            temp_root.as_deref(),
            seed_profile.as_deref(),
            files.as_deref().and_then(std::path::Path::parent),
        )
        .await?;
        let place = match (chrome.incoming_dir(), files) {
            (Some(incoming), Some(folder)) => Place::Chat {
                incoming: incoming.to_path_buf(),
                folder,
            },
            _ => Place::Chrome,
        };
        Self::from_chrome(chrome, place).await
    }

    /// Drive a Chrome on another computer through its DevTools websocket URL.
    /// See [`launch::connect`].
    pub async fn connect(cdp_ws_url: &str) -> Result<Self> {
        Self::from_chrome(launch::connect(cdp_ws_url).await?, Place::Leased).await
    }

    async fn from_chrome(chrome: LaunchedChrome, place: Place) -> Result<Self> {
        let chrome = Arc::new(chrome);
        let downloads = match downloads::Downloads::start(&chrome, place).await {
            Ok(downloads) => downloads,
            Err(error) => {
                chrome.close().await;
                return Err(error);
            }
        };
        Ok(Self {
            chrome,
            page: Arc::new(Mutex::new(None)),
            one_tab: false,
            netcap: Arc::new(Mutex::new(None)),
            downloads: Arc::new(Mutex::new(Some(downloads))),
            readings: Default::default(),
            driven: Default::default(),
            input: Default::default(),
        })
    }

    /// The same browser, but everything that acts on a page acts on this tab. The
    /// active tab stays what it is.
    pub async fn tab(&self, id: &TabId) -> Result<Self> {
        let page = self.page_of(id).await?;
        self.drive(&page);
        Ok(Self {
            page: Arc::new(Mutex::new(Some(page))),
            one_tab: true,
            ..self.clone()
        })
    }

    fn drive(&self, page: &Page) {
        let mut driven = self.driven.lock().unwrap_or_else(PoisonError::into_inner);
        driven.insert(page.target_id().inner().clone());
    }

    /// Whether this tab was ever the active one here, or acted on by its id. In a
    /// browser that a person uses too, the other tabs are theirs.
    pub fn has_driven(&self, id: &TabId) -> bool {
        let driven = self.driven.lock().unwrap_or_else(PoisonError::into_inner);
        driven.contains(&id.0)
    }

    /// The private profile directory of an isolated launch (`None` for the
    /// shared-profile and connected modes).
    pub fn profile_dir(&self) -> Option<std::path::PathBuf> {
        self.chrome.profile_dir().map(std::path::Path::to_path_buf)
    }

    /// The DevTools websocket URL this handle is connected to.
    pub fn websocket_address(&self) -> &str {
        self.chrome.websocket_address()
    }

    /// End this browser for good, on every clone of the handle: the connection,
    /// the Chrome this handle launched, its private profile, and what was
    /// captured. See [`LaunchedChrome::close`] for who waits for what.
    pub async fn close(&self) {
        let ended = self.chrome.close();
        let forget = async {
            // Calls in flight hold these locks, but fail now that the connection
            // is gone.
            self.page.lock().await.take();
            self.netcap.lock().await.take();
            self.downloads.lock().await.take();
            self.readings.lock().await.clear();
        };
        futures::join!(ended, forget);
    }

    /// Quick health check: can we reach the browser over CDP?
    /// Returns false if the websocket/process is gone, allowing callers to
    /// drop this handle and re-launch fresh.
    pub async fn is_alive(&self) -> bool {
        match self.chrome.browser() {
            Ok(browser) => browser.pages().await.is_ok(),
            Err(_) => false,
        }
    }

    /// Get (or create) the active page.
    async fn active_page(&self) -> Result<Page> {
        let mut guard = self.page.lock().await;
        // Reuse our cached page only if it's still alive (the tab wasn't closed).
        if let Some(p) = guard.as_ref() {
            if p.url().await.is_ok() {
                return Ok(p.clone());
            }
            if self.one_tab {
                return Err(BrowserError::NoTab(p.target_id().inner().clone()));
            }
        }
        let browser = self.chrome.browser()?;
        // Prefer an EXISTING real tab — the window the user is actually looking
        // at — over spawning a fresh blank one. This is what stops the agent
        // from opening a brand-new window every turn: when you chat from the
        // side panel, you're already in a browser, so drive that browser's tab.
        // We skip the extension's own pages (chrome-extension://) and devtools.
        let existing = match browser.pages().await {
            Ok(pages) => {
                // Prefer the tab the user is actually LOOKING AT, not an arbitrary
                // one. `document.hasFocus()` is true only for the focused tab in
                // the focused window. Fall back to the last real tab (the prior
                // behavior) when no tab reports focus (e.g. Chrome isn't the
                // foreground app) — so this is strictly better, never worse.
                let mut focused = None;
                let mut fallback = None;
                for p in pages {
                    let url = p.url().await.ok().flatten().unwrap_or_default();
                    // Skip the extension's own pages, devtools, and chrome:// UI.
                    // Anything else (a real site, or even about:blank/newtab the
                    // user has open) is a usable tab to drive.
                    if url.starts_with("chrome-extension://")
                        || url.starts_with("devtools://")
                        || url.starts_with("chrome://")
                    {
                        continue;
                    }
                    let is_focused = p
                        .evaluate("document.hasFocus()")
                        .await
                        .ok()
                        .and_then(|r| r.value().and_then(|v| v.as_bool()))
                        .unwrap_or(false);
                    if is_focused {
                        focused = Some(p);
                    } else {
                        fallback = Some(p);
                    }
                }
                focused.or(fallback)
            }
            Err(_) => None,
        };
        let page = match existing {
            Some(p) => p,
            None => browser
                .new_page("about:blank")
                .await
                .map_err(|e| BrowserError::Cdp(e.to_string()))?,
        };
        self.drive(&page);
        *guard = Some(page.clone());
        Ok(page)
    }

    /// The active page, ready for the mouse and the keyboard. Chrome never answers
    /// a click in a tab that is behind another one, and drops what comes before a
    /// new page was painted.
    async fn page_for_input(&self) -> Result<InputPage> {
        use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
        let turn = self.input.clone().lock_owned().await;
        let page = InputPage {
            page: self.active_page().await?,
            _turn: turn,
        };
        page.execute(PretendFocus::new(true))
            .await
            .map_err(|e| BrowserError::Cdp(e.to_string()))?;
        // A page with nothing on it never says that it was painted.
        let painted = EvaluateParams::builder()
            .expression(
                "new Promise((done) => {
                   const look = () => performance.getEntriesByType('paint').length
                     || performance.now() > 2000 ? done() : setTimeout(look, 20);
                   look();
                 })",
            )
            .await_promise(true)
            .build()
            .map_err(BrowserError::Cdp)?;
        page.evaluate_expression(painted)
            .await
            .map_err(|e| BrowserError::Cdp(e.to_string()))?;
        Ok(page)
    }

    pub async fn navigate(&self, url: &str) -> Result<String> {
        let page = self.active_page().await?;
        page.goto(url)
            .await
            .map_err(|e| BrowserError::Navigation(e.to_string()))?;
        page.wait_for_navigation()
            .await
            .map_err(|e| BrowserError::Navigation(e.to_string()))?;
        let title = page.get_title().await.ok().flatten().unwrap_or_default();
        Ok(title)
    }

    /// JPEG screenshot whose base64 is at most `max_bytes` long: a picture over
    /// the limit is taken once more, smaller, before this gives up.
    pub async fn screenshot(&self, full_page: bool, max_bytes: usize) -> Result<Screenshot> {
        use base64::Engine;
        use chromiumoxide::cdp::browser_protocol::page::{
            CaptureScreenshotFormat, CaptureScreenshotParams, Viewport,
        };
        #[derive(serde::Deserialize)]
        struct Layout {
            x: f64,
            y: f64,
            width: f64,
            height: f64,
            dpr: f64,
        }
        let page = self.active_page().await?;
        let cdp = |e: chromiumoxide::error::CdpError| BrowserError::Cdp(e.to_string());
        let area = if full_page {
            "x:0,y:0,width:document.documentElement.scrollWidth,height:document.documentElement.scrollHeight"
        } else {
            "x:scrollX,y:scrollY,width:innerWidth,height:innerHeight"
        };
        let layout: String = page
            .evaluate(format!("JSON.stringify({{{area},dpr:devicePixelRatio}})"))
            .await
            .map_err(cdp)?
            .into_value()
            .map_err(|e| BrowserError::Cdp(e.to_string()))?;
        let layout: Layout =
            serde_json::from_str(&layout).map_err(|e| BrowserError::Cdp(e.to_string()))?;
        let mut size = 0;
        for (quality, max_width) in [(60, 1280.0), (40, 960.0)] {
            let clip = Viewport {
                x: layout.x,
                y: layout.y,
                width: layout.width,
                height: layout.height,
                scale: perception::capture_scale(
                    layout.width,
                    layout.height,
                    layout.dpr,
                    max_width,
                ),
            };
            let params = CaptureScreenshotParams::builder()
                .format(CaptureScreenshotFormat::Jpeg)
                .quality(quality)
                .clip(clip)
                .capture_beyond_viewport(full_page)
                .build();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(page.execute(params).await.map_err(cdp)?.result.data)
                .map_err(|e| BrowserError::Cdp(e.to_string()))?;
            let (width, height) = perception::jpeg_size(&bytes)
                .ok_or_else(|| BrowserError::Cdp("the screenshot is not a JPEG".into()))?;
            let data = base64::engine::general_purpose::STANDARD.encode(bytes);
            if data.len() <= max_bytes {
                return Ok(Screenshot {
                    data,
                    width,
                    height,
                    css_width: layout.width,
                    css_height: layout.height,
                });
            }
            size = data.len();
        }
        Err(BrowserError::ScreenshotTooLarge(size))
    }

    /// Click the one element a CSS selector matches (precise path): a ref in the
    /// frame it names, any other selector in the page itself. Clicks nothing when
    /// it matches none or several; see [`perception::click_decision`].
    pub async fn click_selector(&self, selector: &str) -> Result<()> {
        let page = self.page_for_input().await?;
        let frame = match reading::parse_ref(selector) {
            Some((id, frame)) => {
                let readings = self.readings.lock().await;
                let mut readings = readings.values();
                let found = readings.find_map(|kept| Some((kept, kept.frame_id(id, frame)?)));
                let (kept, frame) = found.ok_or(BrowserError::StaleRef)?;
                if kept.tab != page.target_id().as_ref() {
                    return Err(BrowserError::RefOfTab(kept.tab.clone()));
                }
                Some(frame.to_string())
            }
            None => None,
        };
        let point = frames::Tab::open(self.websocket_address(), page.target_id().as_ref())
            .await?
            .locate(frame.as_deref(), selector)
            .await?;
        click(&page, point).await
    }

    /// Click a raw viewport coordinate (works on canvas/video/anything).
    pub async fn click_xy(&self, x: f64, y: f64) -> Result<()> {
        let page = self.page_for_input().await?;
        click(&page, Point::new(x, y)).await
    }

    /// Type text into the currently focused element (real keystrokes). Each
    /// char is dispatched as its own key event, mirroring chromiumoxide's
    /// internal `type_str` — but on the public `Page` via raw CDP.
    pub async fn type_text(&self, text: &str) -> Result<()> {
        let page = self.page_for_input().await?;
        for ch in text.split("").filter(|s| !s.is_empty()) {
            dispatch_char(&page, ch).await?;
        }
        Ok(())
    }

    /// Press a key or a combo, e.g. "Enter" or "Ctrl+A" (see [`keys`]). An
    /// unknown name is an error; nothing is typed into the page.
    pub async fn press_key(&self, key: &str) -> Result<()> {
        let chord = keys::parse_key(key).map_err(BrowserError::InvalidKey)?;
        let events = chord_events(&chord)?;
        let page = self.page_for_input().await?;
        send_keys(&page, events).await
    }

    /// Scroll the page by a delta via window.scrollBy.
    pub async fn scroll_by(&self, dx: f64, dy: f64) -> Result<()> {
        let page = self.active_page().await?;
        page.evaluate(format!("window.scrollBy({dx},{dy})"))
            .await
            .map_err(|e| BrowserError::Cdp(e.to_string()))?;
        Ok(())
    }

    /// Hybrid structured read of the page and its frames, no larger than `budget`.
    /// The whole reading is kept until the tab's next one; `request.from` goes on
    /// in it.
    pub async fn read_page(
        &self,
        budget: &ReadBudget,
        request: ReadRequest<'_>,
    ) -> Result<PageRead> {
        if let Some(from) = request.from {
            self.chrome.browser()?;
            let readings = self.readings.lock().await;
            let kept = readings
                .values()
                .find(|kept| kept.goes_on_at(from))
                .cloned();
            drop(readings);
            let kept = kept.ok_or(BrowserError::ReadingOver)?;
            let mut read = kept.answer(request, budget)?;
            let now = self.whole_page(&kept.tab, None).await;
            if !now.is_ok_and(|now| now.same_content(&kept)) {
                read.note = Some(
                    "The page has changed since; this is what it said before. \
                     Call browser_read_page without `from` to read it anew.",
                );
            }
            return Ok(read);
        }
        let page = self.active_page().await?;
        let id = reading::new_id();
        let whole = self
            .whole_page(page.target_id().as_ref(), Some(&id))
            .await?;
        let read = whole.answer(request, budget);
        let tabs = self.snapshot_pages().await?;
        let mut readings = self.readings.lock().await;
        self.chrome.browser()?;
        readings.retain(|tab, _| tabs.iter().any(|page| page.target_id().as_ref() == tab));
        readings.insert(whole.tab.clone(), Arc::new(whole));
        read
    }

    async fn whole_page(&self, tab: &str, mark: Option<&str>) -> Result<reading::Reading> {
        let opened = frames::Tab::open(self.websocket_address(), tab).await?;
        opened.read(tab, mark).await
    }

    /// Evaluate arbitrary JS, return its result as a JSON string.
    pub async fn eval_js(&self, source: &str) -> Result<String> {
        let page = self.active_page().await?;
        let val = page
            .evaluate(source)
            .await
            .map_err(|e| BrowserError::Cdp(e.to_string()))?;
        Ok(val.value().map(|v| v.to_string()).unwrap_or_default())
    }

    /// Recent network requests via the Performance API (resource timings).
    pub async fn read_network(&self) -> Result<String> {
        self.eval_js(
            "JSON.stringify(performance.getEntriesByType('resource').slice(-50).map(e=>({name:e.name,type:e.initiatorType,dur:Math.round(e.duration)})))",
        )
        .await
    }

    /// Console capture. Installs a tiny buffer on first call, returns it after.
    pub async fn read_console(&self) -> Result<String> {
        self.eval_js(
            "(()=>{if(!window.__oceanLogs){window.__oceanLogs=[];['log','warn','error'].forEach(k=>{const o=console[k];console[k]=(...a)=>{window.__oceanLogs.push(k+': '+a.join(' '));o.apply(console,a)}})}return JSON.stringify(window.__oceanLogs.slice(-100))})()",
        )
        .await
    }

    // --- shell-layer support (see shell.rs) -------------------------------
    // The shell module needs to coordinate with the cached active page and the
    // underlying chromiumoxide Browser. These are crate-internal seams so tab
    // control and page-level tools share one notion of "the active tab".

    /// Snapshot every open page. All shell tab operations work off that
    /// snapshot.
    pub(crate) async fn snapshot_pages(&self) -> Result<Vec<Page>> {
        self.chrome
            .browser()?
            .pages()
            .await
            .map_err(|e| BrowserError::Cdp(e.to_string()))
    }

    pub(crate) async fn page_of(&self, id: &TabId) -> Result<Page> {
        let mut pages = self.snapshot_pages().await?.into_iter();
        pages
            .find(|page| page.target_id().as_ref() == id.0.as_str())
            .ok_or_else(|| BrowserError::NoTab(id.0.clone()))
    }

    /// Open a new page at `url`. Returns the page.
    pub(crate) async fn new_page(&self, url: &str) -> Result<Page> {
        self.chrome
            .browser()?
            .new_page(url)
            .await
            .map_err(|e| BrowserError::Cdp(e.to_string()))
    }

    /// The CDP target id of the currently cached active page, if any is live.
    pub(crate) async fn active_target_id(&self) -> Option<shell::TabId> {
        let guard = self.page.lock().await;
        let p = guard.as_ref()?;
        // Only report it if the tab is still alive.
        if p.url().await.is_ok() {
            Some(shell::TabId(p.target_id().inner().clone()))
        } else {
            None
        }
    }

    /// Make `page` the active page that subsequent page-level tools act on.
    pub(crate) async fn set_active_page(&self, page: Page) {
        self.drive(&page);
        *self.page.lock().await = Some(page);
    }

    /// Drop the active-page cache if it points at `id` (e.g. that tab was
    /// closed), so the next page-level call re-resolves a live tab.
    pub(crate) async fn clear_active_if(&self, id: &shell::TabId) {
        let mut guard = self.page.lock().await;
        let is_match = match guard.as_ref() {
            Some(p) => p.target_id().as_ref() == id.0.as_str(),
            None => false,
        };
        if is_match {
            *guard = None;
        }
    }
}

/// A page that behaves as if it was in front and had the focus, until this is
/// dropped. Every DevTools client sees that, also the one that looks for the tab
/// in front to show it to a person.
#[cfg(feature = "legacy-chromium")]
struct InputPage {
    page: Page,
    _turn: tokio::sync::OwnedMutexGuard<()>,
}

#[cfg(feature = "legacy-chromium")]
impl std::ops::Deref for InputPage {
    type Target = Page;
    fn deref(&self) -> &Page {
        &self.page
    }
}

#[cfg(feature = "legacy-chromium")]
impl Drop for InputPage {
    fn drop(&mut self) {
        // The first poll puts the command in line, before whatever comes next.
        let _ = self.page.execute(PretendFocus::new(false)).now_or_never();
    }
}

#[cfg(feature = "legacy-chromium")]
async fn click(page: &Page, point: Point) -> Result<()> {
    let clicked = page.click(point).await;
    clicked.map_err(|error| BrowserError::Cdp(error.to_string()))?;
    Ok(())
}

/// CDP's bit for each modifier, in the order they are pressed.
#[cfg(feature = "legacy-chromium")]
const MODIFIERS: [(&str, i64); 4] = [("Control", 2), ("Alt", 1), ("Shift", 8), ("Meta", 4)];

/// The keyDown/keyUp pair for one key. Mirrors chromiumoxide's internal
/// `press_key` (which isn't exposed on the public `Page`): for printable single
/// chars the `text` field drives the inserted character. With a modifier other
/// than Shift held, no text goes along, so `Ctrl+A` never types an "a".
#[cfg(feature = "legacy-chromium")]
fn key_pair(
    def: &chromiumoxide::keys::KeyDefinition,
    modifiers: i64,
    command: Option<&str>,
) -> Result<[KeyEvent; 2]> {
    let mut cmd = KeyEvent::builder()
        .key(def.key)
        .code(def.code)
        .windows_virtual_key_code(def.key_code)
        .native_virtual_key_code(def.key_code);
    if modifiers != 0 {
        cmd = cmd.modifiers(modifiers);
    }
    let text = def.text.or((def.key.len() == 1).then_some(def.key));
    let down_type = match text {
        Some(text) if modifiers & !8 == 0 => {
            cmd = cmd.text(text);
            KeyEventType::KeyDown
        }
        _ => KeyEventType::RawKeyDown,
    };
    let mut down = cmd.clone().r#type(down_type);
    if let Some(command) = command {
        down = down.command(command);
    }
    Ok([
        down.build().map_err(BrowserError::Cdp)?,
        cmd.r#type(KeyEventType::KeyUp)
            .build()
            .map_err(BrowserError::Cdp)?,
    ])
}

/// Every event for a key press: modifiers down, the key, modifiers up in
/// reverse order.
#[cfg(feature = "legacy-chromium")]
fn chord_events(chord: &keys::KeyChord) -> Result<Vec<KeyEvent>> {
    // A key the parser knows but the table does not is an error, never text.
    let find = |key: &str| {
        chromiumoxide::keys::get_key_definition(key)
            .ok_or_else(|| BrowserError::InvalidKey(format!("the browser has no key {key:?}")))
    };
    let held = [chord.ctrl, chord.alt, chord.shift, chord.meta];
    let (mut downs, mut ups, mut mask) = (Vec::new(), Vec::new(), 0);
    for ((name, bit), _) in MODIFIERS.iter().zip(held).filter(|(_, held)| *held) {
        let [_, up] = key_pair(find(name)?, mask, None)?;
        mask |= bit;
        let [down, _] = key_pair(find(name)?, mask, None)?;
        downs.push(down);
        ups.insert(0, up);
    }
    downs.extend(key_pair(
        find(&chord.key)?,
        mask,
        keys::edit_command(chord),
    )?);
    downs.extend(ups);
    Ok(downs)
}

/// Type one character. This is the only path that may insert raw text.
#[cfg(feature = "legacy-chromium")]
async fn dispatch_char(page: &Page, key: &str) -> Result<()> {
    let events = match chromiumoxide::keys::get_key_definition(key) {
        Some(def) => key_pair(def, 0, None)?,
        None => {
            // No US-layout key definition — an accented char (café), a smart
            // quote / em-dash, emoji, or a non-Latin script. Don't fail the whole
            // type_text: insert the raw character via the CDP `text` field. A
            // keyDown carrying `text` inserts that character regardless of
            // keyboard layout (what an IME or paste does), where a layout lookup
            // can't. Without this, one accented char in a name aborts the typing.
            let event = |kind| {
                let event = KeyEvent::builder().r#type(kind).text(key).build();
                event.map_err(BrowserError::Cdp)
            };
            [event(KeyEventType::KeyDown)?, event(KeyEventType::KeyUp)?]
        }
    };
    send_keys(page, events).await
}

/// Send key events in order. After a failure nothing more is pressed, but keys
/// already down are still let go.
#[cfg(feature = "legacy-chromium")]
async fn send_keys(page: &Page, events: impl IntoIterator<Item = KeyEvent>) -> Result<()> {
    let mut result = Ok(());
    for event in events {
        if result.is_err() && event.r#type != KeyEventType::KeyUp {
            continue;
        }
        if let Err(error) = page.execute(event).await {
            result = result.and(Err(BrowserError::Cdp(error.to_string())));
        }
    }
    result
}

#[cfg(all(test, feature = "legacy-chromium"))]
mod key_tests {
    use super::*;

    /// Each event as `type key modifiers text command`.
    fn events(input: &str) -> Vec<String> {
        let chord = keys::parse_key(input).unwrap();
        let events = chord_events(&chord).unwrap();
        let line = |event: KeyEvent| {
            format!(
                "{} {} {} {:?} {}",
                event.r#type.as_ref(),
                event.key.unwrap(),
                event.modifiers.unwrap_or_default(),
                event.text.unwrap_or_default(),
                event.commands.unwrap_or_default().join(",")
            )
        };
        events.into_iter().map(line).collect()
    }

    #[test]
    fn a_plain_key_is_one_press() {
        assert_eq!(
            events("enter"),
            ["keyDown Enter 0 \"\\r\" ", "keyUp Enter 0 \"\\r\" "]
        );
        assert_eq!(events("a"), ["keyDown a 0 \"a\" ", "keyUp a 0 \"a\" "]);
    }

    #[test]
    fn a_shortcut_holds_its_modifiers_and_types_nothing() {
        assert_eq!(
            events("Ctrl+A"),
            [
                "rawKeyDown Control 2 \"\" ",
                "rawKeyDown a 2 \"\" selectAll",
                "keyUp a 2 \"\" ",
                "keyUp Control 0 \"\" ",
            ]
        );
        assert_eq!(
            events("Cmd+Shift+T"),
            [
                "rawKeyDown Shift 8 \"\" ",
                "rawKeyDown Meta 12 \"\" ",
                "rawKeyDown T 12 \"\" ",
                "keyUp T 12 \"\" ",
                "keyUp Meta 8 \"\" ",
                "keyUp Shift 0 \"\" ",
            ]
        );
        // Shift alone still types.
        assert_eq!(events("Shift+a")[1], "keyDown A 8 \"A\" ");
    }

    #[test]
    fn the_browser_knows_every_key_the_parser_does() {
        for key in keys::names().chain((' '..='~').map(String::from)) {
            let chord = keys::KeyChord {
                key,
                ..Default::default()
            };
            chord_events(&chord).unwrap();
        }
    }
}
