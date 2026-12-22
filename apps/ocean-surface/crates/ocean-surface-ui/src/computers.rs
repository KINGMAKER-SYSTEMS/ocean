//! Computers — every agent's own computer, watched at once.
//!
//! Renders the daemon's browser-pool boxes (`GET /v1/browser/boxes`) as a grid
//! of view-only noVNC frames. A session's phone is a box of its own (`kind`
//! `phone`, id `phone:<session>`): it gets a portrait tile and the same watch
//! and take-over flow, frame sandbox included. A box is addressed by its `id`
//! everywhere here. Opening one shows it large; Take over asks the
//! daemon for operator control (`POST /v1/browser/boxes/{id}/takeover`) and
//! only then swaps the frame to the interactive `vnc_url` that answer carries
//! (the list never has it). Hand back (`DELETE .../takeover`) swaps back to
//! the view-only frame and forgets the link. The daemon owns control state: a
//! failed call leaves the view exactly as it was and shows the error.
//!
//! Both calls need the daemon's operator authority and go the way every other
//! owner mutation goes: the native shell attaches the key on Tauri, the web
//! proxy attaches it for its logged-in session. While this view holds a box it
//! refreshes the takeover every 45s with the refresh-only POST
//! (`{"refresh":true}`), which the daemon refuses with 409 once the takeover
//! lapsed or was handed back elsewhere; the daemon releases a box 120s after
//! the last POST, and past 105s without a confirmed refresh this view drops
//! the hold itself, so a sleeping laptop or a dead tab never leaves an agent
//! paused or re-pauses one. Leaving the focused box, closing the view or
//! unmounting it sends DELETE at once, best effort; a grant that answers after
//! the operator left (or after unmount) is handed straight back. A failed
//! heartbeat shows the error and drops back to the view-only frame.
//!
//! The list is polled while the view is mounted; the daemon pushes no box
//! events. Both noVNC URLs carry their secret in the fragment, so they are
//! never logged.

use gloo_net::http::{Request, RequestBuilder};
use gloo_timers::future::TimeoutFuture;
use std::sync::{Arc, Mutex};

use leptos::prelude::*;
use serde::Deserialize;
use wasm_bindgen::{closure::Closure, JsCast};
use wasm_bindgen_futures::spawn_local;

use crate::daemon::{encode_path_segment, Daemon};

const BOXES_PATH: &str = "/v1/browser/boxes";
/// noVNC needs scripts, its own origin (websocket, settings), pointer lock
/// and its forms. No top navigation and no popups: a compromised pool page
/// cannot move or replace the Surface window.
const FRAME_SANDBOX: &str = "allow-scripts allow-same-origin allow-pointer-lock allow-forms";
const POLL_MS: u32 = 4_000;
/// Re-POST takeover this often while holding a box (daemon expiry is 120s).
const HEARTBEAT_MS: f64 = 45_000.0;
/// The daemon releases a takeover 120s after the last POST it accepted. Past
/// this much since the last confirmed one (15s margin) the hold is treated as
/// lapsed locally: a late refresh must never re-take a box that already let
/// its agent resume.
const LAPSE_MS: f64 = 105_000.0;
/// The refresh-only heartbeat body: the daemon answers 409 `takeover_lapsed`
/// instead of granting a new takeover.
const REFRESH_BODY: &str = r#"{"refresh":true}"#;
/// Our name for a refresh the daemon refused because the takeover lapsed or
/// was handed back elsewhere.
pub(crate) const LAPSED: &str = "takeover_lapsed";
/// How often the heartbeat loop checks whether one is due.
const HEARTBEAT_TICK_MS: u32 = 5_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum BoxKind {
    Phone,
    /// Also any kind this build does not know: it is shown as a computer.
    #[default]
    #[serde(other)]
    Desktop,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct BrowserBox {
    /// What the takeover routes take. A daemon from before phones sends none;
    /// the session id is used then.
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub kind: BoxKind,
    /// The session that owns the box; its title names the tile.
    pub session_id: String,
    #[serde(default)]
    pub vnc_view_url: String,
    #[serde(default)]
    pub operator_control: bool,
}

#[derive(Deserialize)]
struct BoxesReply {
    #[serde(default)]
    boxes: Vec<BrowserBox>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct ControlReply {
    /// The box the answer is about; absent from a daemon from before phones.
    #[serde(default)]
    pub id: Option<String>,
    pub session_id: String,
    pub operator_control: bool,
    /// The interactive noVNC link, only in a takeover (or heartbeat) answer.
    #[serde(default)]
    pub vnc_url: Option<String>,
}

impl ControlReply {
    fn is_for(&self, box_id: &str) -> bool {
        self.id.as_deref().unwrap_or(&self.session_id) == box_id
    }
}

/// What a box is called: its session's title, and that it is a phone.
pub(crate) fn box_label(session_title: &str, kind: BoxKind) -> String {
    match kind {
        BoxKind::Desktop => session_title.to_string(),
        BoxKind::Phone => format!("{session_title} (phone)"),
    }
}

/// Decode the list reply. Rows without a session id cannot be addressed by
/// takeover, so they are dropped rather than shown.
pub(crate) fn parse_boxes(body: &str) -> Result<Vec<BrowserBox>, String> {
    let reply: BoxesReply =
        serde_json::from_str(body).map_err(|_| "Unreadable computers list".to_string())?;
    Ok(reply
        .boxes
        .into_iter()
        .filter(|b| !b.session_id.trim().is_empty())
        .map(|mut b| {
            if b.id.trim().is_empty() {
                b.id = b.session_id.clone();
            }
            b
        })
        .collect())
}

/// A frame source from the wire, or `None`. Only http(s) is accepted: a
/// `javascript:` or `data:` URL in an iframe would run in this origin.
pub(crate) fn frame_src(url: &str) -> Option<String> {
    let url = url.trim();
    let scheme = url.split_once("://")?.0;
    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        .then(|| url.to_string())
}

fn boxes_url(base: &str) -> String {
    format!("{}{BOXES_PATH}", base.trim_end_matches('/'))
}

fn takeover_url(base: &str, box_id: &str) -> String {
    format!(
        "{}/v1/browser/boxes/{}/takeover",
        base.trim_end_matches('/'),
        encode_path_segment(box_id)
    )
}

/// The plainest error a failed reply supports: the daemon's `error` field, a
/// short plain-text body, or the status.
pub(crate) fn reply_error(status: u16, body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(error) = value.get("error").and_then(|e| e.as_str()) {
            if !error.trim().is_empty() {
                return error.trim().to_string();
            }
        }
    }
    let text = body.trim();
    if !text.is_empty() && text.len() <= 200 && !text.contains('\n') && !text.starts_with('{') {
        return text.to_string();
    }
    format!("HTTP {status}")
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ComputersState {
    pub boxes: Vec<BrowserBox>,
    pub loaded: bool,
    pub focused: Option<String>,
    /// Session whose takeover/hand-back call is in flight.
    pub pending: Option<String>,
    pub list_error: Option<String>,
    pub control_error: Option<String>,
    /// The box this view took over and must keep alive or hand back.
    pub held: Option<String>,
    /// Interactive link from the daemon's takeover answer for `held`. Exists
    /// only while held; never kept after hand back.
    control_url: Option<String>,
    /// Bumped whenever a control call starts or ends, so a list read or
    /// heartbeat that began before it cannot undo the daemon's newer answer.
    control_seq: u64,
    /// Start time (ms) of the last takeover POST for `held`.
    heartbeat_at: f64,
    /// When the daemon last confirmed the hold (ms): take over answered, or
    /// the start of the last successful refresh.
    confirmed_at: f64,
    heartbeat_inflight: bool,
}

impl ComputersState {
    pub fn poll_ticket(&self) -> u64 {
        self.control_seq
    }

    pub fn listed(&mut self, ticket: u64, result: Result<Vec<BrowserBox>, String>) {
        if ticket != self.control_seq {
            return;
        }
        match result {
            Ok(boxes) => {
                self.boxes = boxes;
                self.loaded = true;
                self.list_error = None;
                if self
                    .focused
                    .as_ref()
                    .is_some_and(|id| !self.boxes.iter().any(|b| &b.id == id))
                {
                    self.focused = None;
                    self.control_error = None;
                }
                // The daemon released (or dropped) a box this view held.
                if self
                    .held
                    .as_ref()
                    .is_some_and(|id| !self.boxes.iter().any(|b| &b.id == id && b.operator_control))
                {
                    self.drop_hold();
                }
            }
            Err(error) => self.list_error = Some(error),
        }
    }

    /// Move focus. Returns the box to hand back when focus leaves the one
    /// this view holds.
    pub fn focus(&mut self, box_id: Option<String>) -> Option<String> {
        let release = if self.held.is_some() && self.held != box_id {
            self.release_on_close()
        } else {
            None
        };
        self.focused = box_id;
        self.control_error = None;
        release
    }

    /// Forget the held box and its control link together.
    fn drop_hold(&mut self) -> Option<String> {
        self.control_url = None;
        self.held.take()
    }

    /// Give up the held box (close or unmount); the caller sends DELETE.
    pub fn release_on_close(&mut self) -> Option<String> {
        let held = self.drop_hold()?;
        self.control_seq = self.control_seq.wrapping_add(1);
        self.heartbeat_inflight = false;
        Some(held)
    }

    /// The focused box's frame: the takeover answer's link while this view
    /// holds it, else the view-only link from the list.
    pub fn focused_frame(&self) -> Option<String> {
        let b = self.focused_box()?;
        if self.held.as_ref() == Some(&b.id) {
            if let Some(url) = &self.control_url {
                return Some(url.clone());
            }
        }
        frame_src(&b.vnc_view_url)
    }

    pub fn holds_focused(&self) -> bool {
        self.held.is_some() && self.held == self.focused
    }

    /// The held box when its takeover is due to be refreshed at `now` (ms).
    /// Never once the hold may have lapsed at the daemon.
    pub fn heartbeat_due(&self, now: f64) -> Option<String> {
        if self.pending.is_some() || self.heartbeat_inflight {
            return None;
        }
        let held = self.held.as_ref()?;
        (now - self.confirmed_at < LAPSE_MS && now - self.heartbeat_at >= HEARTBEAT_MS)
            .then(|| held.clone())
    }

    /// Drop a hold the daemon may already have released (a sleeping laptop,
    /// a hidden window) instead of refreshing it. Nothing is sent: the daemon
    /// has released it, or will within the margin.
    pub fn expire_if_lapsed(&mut self, now: f64) {
        if self.held.is_some() && now - self.confirmed_at >= LAPSE_MS {
            self.release_on_close();
        }
    }

    pub fn heartbeat_started(&mut self, now: f64) -> u64 {
        self.heartbeat_inflight = true;
        self.heartbeat_at = now;
        self.control_seq
    }

    /// A failed or refused heartbeat drops back to the view-only frame and
    /// says why. Answers overtaken by a newer control call are ignored.
    pub fn heartbeat_finished(
        &mut self,
        ticket: u64,
        box_id: &str,
        result: Result<ControlReply, String>,
    ) {
        if ticket != self.control_seq {
            return;
        }
        self.heartbeat_inflight = false;
        if self.held.as_deref() != Some(box_id) {
            return;
        }
        let error = match result {
            Ok(reply) if reply.is_for(box_id) && reply.operator_control => {
                // The daemon may rotate the link; keep the current one if not.
                if let Some(url) = reply.vnc_url.as_deref().and_then(frame_src) {
                    self.control_url = Some(url);
                }
                self.confirmed_at = self.heartbeat_at;
                return;
            }
            // Lapsed, or handed back from another view: the header's status
            // and button already say so.
            Err(error) if error == LAPSED => None,
            Ok(_) => Some("Control ended".to_string()),
            Err(error) => Some(error),
        };
        self.drop_hold();
        self.control_error = error;
    }

    pub fn focused_box(&self) -> Option<&BrowserBox> {
        let id = self.focused.as_ref()?;
        self.boxes.iter().find(|b| &b.id == id)
    }

    /// Start a control call for `box_id`; `false` while one is in flight.
    pub fn begin_control(&mut self, box_id: &str) -> bool {
        if self.pending.is_some() {
            return false;
        }
        self.pending = Some(box_id.to_string());
        self.control_error = None;
        self.control_seq = self.control_seq.wrapping_add(1);
        true
    }

    /// Apply a take over / hand back answer. Returns a box to hand back at
    /// once: control granted without a usable link would pause the agent with
    /// no way to drive it, and control granted after the operator already
    /// left that box would pause it unseen.
    pub fn control_finished(
        &mut self,
        box_id: &str,
        result: Result<ControlReply, String>,
        now: f64,
    ) -> Option<String> {
        self.pending = None;
        self.control_seq = self.control_seq.wrapping_add(1);
        self.heartbeat_inflight = false;
        match result {
            Ok(reply) if reply.is_for(box_id) => {
                let link = reply.vnc_url.as_deref().and_then(frame_src);
                if reply.operator_control && link.is_none() {
                    self.control_error = Some("Takeover answer had no control link".into());
                    if self.held.as_deref() == Some(box_id) {
                        self.drop_hold();
                    }
                    return Some(box_id.to_string());
                }
                if reply.operator_control && self.focused.as_deref() != Some(box_id) {
                    return Some(box_id.to_string());
                }
                if let Some(b) = self.boxes.iter_mut().find(|b| b.id == box_id) {
                    b.operator_control = reply.operator_control;
                }
                if reply.operator_control {
                    self.held = Some(box_id.to_string());
                    self.control_url = link;
                    self.heartbeat_at = now;
                    self.confirmed_at = now;
                } else if self.held.as_deref() == Some(box_id) {
                    self.drop_hold();
                }
            }
            Ok(_) => self.control_error = Some("Daemon answered for another computer".into()),
            Err(error) => self.control_error = Some(error),
        }
        None
    }
}

async fn read_reply(request: RequestBuilder) -> Result<String, String> {
    let resp = request
        .send()
        .await
        .map_err(|_| "Daemon unreachable".to_string())?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if (200..300).contains(&status) {
        Ok(body)
    } else {
        Err(reply_error(status, &body))
    }
}

async fn fetch_boxes(base: &str) -> Result<Vec<BrowserBox>, String> {
    parse_boxes(&read_reply(Request::get(&boxes_url(base))).await?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Control {
    /// First Take over: a plain POST.
    Take,
    /// Heartbeat: POST `{"refresh":true}`, which never starts a new takeover.
    Refresh,
    /// DELETE.
    HandBack,
}

impl Control {
    /// The native shell's fixed owner-mutation kind; the shell builds the
    /// method, path and (for a refresh) the fixed body itself.
    fn kind(self) -> &'static str {
        match self {
            Self::Take => "browser_takeover",
            Self::Refresh => "browser_takeover_refresh",
            Self::HandBack => "browser_hand_back",
        }
    }
}

/// Read a control answer. A refresh refused with 409 means the takeover
/// lapsed or was handed back elsewhere.
pub(crate) fn control_reply(
    mode: Control,
    status: u16,
    body: &str,
) -> Result<ControlReply, String> {
    if !(200..300).contains(&status) {
        if mode == Control::Refresh && status == 409 {
            return Err(LAPSED.to_string());
        }
        return Err(reply_error(status, body));
    }
    serde_json::from_str(body).map_err(|_| "Unreadable takeover reply".to_string())
}

/// Take over, refresh or hand back with operator authority: through the
/// native shell on Tauri, else to `base`, where the web proxy attaches the
/// key for its logged-in session (a direct daemon refuses).
async fn set_control(base: &str, box_id: &str, mode: Control) -> Result<ControlReply, String> {
    let (status, body) =
        match crate::host::room_owner_mutation(mode.kind(), None, Some(box_id), "").await {
            Some(Ok(reply)) => (reply.status, reply.body),
            Some(Err(code)) => return Err(code),
            None => {
                let url = takeover_url(base, box_id);
                let sent = match mode {
                    Control::Take => Request::post(&url).send().await,
                    Control::HandBack => Request::delete(&url).send().await,
                    Control::Refresh => match Request::post(&url)
                        .header("content-type", "application/json")
                        .body(REFRESH_BODY)
                    {
                        Ok(request) => request.send().await,
                        Err(_) => return Err("Daemon unreachable".into()),
                    },
                };
                let resp = sent.map_err(|_| "Daemon unreachable".to_string())?;
                (resp.status(), resp.text().await.unwrap_or_default())
            }
        };
    control_reply(mode, status, &body)
}

/// Best-effort hand back when leaving, closing or unmounting.
fn release(base: RwSignal<String>, box_id: String) {
    let Some(url) = base.try_get_untracked() else {
        return;
    };
    spawn_local(async move {
        let _ = set_control(&url, &box_id, Control::HandBack).await;
    });
}

/// A take over that answers after the view is gone must be handed back: no
/// one is left to drive it or to refresh it.
pub(crate) fn orphaned_grant(mode: Control, result: &Result<ControlReply, String>) -> bool {
    mode == Control::Take && matches!(result, Ok(reply) if reply.operator_control)
}

#[component]
pub fn Computers(daemon: Daemon, open: RwSignal<bool>) -> impl IntoView {
    let state = RwSignal::new(ComputersState::default());
    let base = daemon.url;
    let sessions = daemon.session_list;
    daemon.fetch_sessions();

    // Ends once `state` is disposed (the view closed): try_* hand back None.
    spawn_local(async move {
        while let Some(ticket) = state.try_with_untracked(ComputersState::poll_ticket) {
            let Some(url) = base.try_get_untracked() else {
                break;
            };
            let result = fetch_boxes(&url).await;
            if state.try_update(|s| s.listed(ticket, result)).is_none() {
                break;
            }
            TimeoutFuture::new(POLL_MS).await;
        }
    });

    // Heartbeat: keep a held box alive; ends with `state`.
    spawn_local(async move {
        loop {
            TimeoutFuture::new(HEARTBEAT_TICK_MS).await;
            let now = js_sys::Date::now();
            let Some(due) = state.try_update(|s| {
                s.expire_if_lapsed(now);
                s.heartbeat_due(now)
            }) else {
                break;
            };
            let Some(id) = due else { continue };
            let Some(ticket) = state.try_update(|s| s.heartbeat_started(now)) else {
                break;
            };
            let url = base.get_untracked();
            spawn_local(async move {
                let result = set_control(&url, &id, Control::Refresh).await;
                let _ = state.try_update(|s| s.heartbeat_finished(ticket, &id, result));
            });
        }
    });

    // Unmount hands back whatever this view still holds. The mirror outlives
    // `state`, which may already be disposed when cleanup runs.
    let held_mirror = Arc::new(Mutex::new(None::<String>));
    Effect::new({
        let held_mirror = Arc::clone(&held_mirror);
        move |_| {
            let held = state.with(|s| s.held.clone());
            if let Ok(mut slot) = held_mirror.lock() {
                *slot = held;
            }
        }
    });
    on_cleanup(move || {
        if let Some(id) = held_mirror.lock().ok().and_then(|mut slot| slot.take()) {
            release(base, id);
        }
    });

    let set_focus = move |next: Option<String>| {
        if let Some(id) = state.try_update(|s| s.focus(next)).flatten() {
            release(base, id);
        }
    };

    let title_of = move |id: &str| -> String {
        sessions
            .with(|list| {
                list.iter()
                    .find(|s| s.id == id && !s.title.trim().is_empty())
                    .map(|s| s.title.clone())
            })
            .unwrap_or_else(|| id.to_string())
    };

    let control = move |take: bool| {
        let Some(id) = state.with_untracked(|s| s.focused.clone()) else {
            return;
        };
        if !state.try_update(|s| s.begin_control(&id)).unwrap_or(false) {
            return;
        }
        let mode = if take {
            Control::Take
        } else {
            Control::HandBack
        };
        let url = base.get_untracked();
        spawn_local(async move {
            let result = set_control(&url, &id, mode).await;
            let now = js_sys::Date::now();
            let orphaned = orphaned_grant(mode, &result);
            match state.try_update(|s| s.control_finished(&id, result, now)) {
                Some(Some(release_id)) => release(base, release_id),
                Some(None) => {}
                // Unmounted while pending.
                None if orphaned => release(base, id),
                None => {}
            }
        });
    };

    let focused_id = Memo::new(move |_| state.with(|s| s.focused_box().map(|b| b.id.clone())));
    let focused_phone = Memo::new(move |_| {
        state.with(|s| s.focused_box().is_some_and(|b| b.kind == BoxKind::Phone))
    });
    // A box is named after its session; a phone says that it is one.
    let box_title = move |id: &str| -> String {
        let found = state.with(|s| {
            s.boxes
                .iter()
                .find(|b| b.id == id)
                .map(|b| (b.session_id.clone(), b.kind))
        });
        match found {
            Some((session, kind)) => box_label(&title_of(&session), kind),
            None => id.to_string(),
        }
    };
    let focused_src = Memo::new(move |_| state.with(ComputersState::focused_frame));
    let focused_control =
        Memo::new(move |_| state.with(|s| s.focused_box().is_some_and(|b| b.operator_control)));
    let holding = Memo::new(move |_| state.with(ComputersState::holds_focused));
    let busy = Memo::new(move |_| state.with(|s| s.pending.is_some()));

    // Escape on a focused computer returns to the grid. The listener sits on
    // the document, which hears the key before the app's window-level reveal
    // rail; preventing default there keeps the rail from closing the view.
    // Keys typed inside a noVNC frame never reach this document.
    let on_escape =
        Closure::<dyn Fn(web_sys::KeyboardEvent)>::new(move |e: web_sys::KeyboardEvent| {
            if e.key() == "Escape"
                && !e.default_prevented()
                && state.try_with_untracked(|s| s.focused.is_some()) == Some(true)
            {
                e.prevent_default();
                set_focus(None);
            }
        });
    let doc = document();
    let _ = doc.add_event_listener_with_callback("keydown", on_escape.as_ref().unchecked_ref());
    let listener = send_wrapper::SendWrapper::new((doc, on_escape));
    on_cleanup(move || {
        let (doc, on_escape) = listener.take();
        let _ =
            doc.remove_event_listener_with_callback("keydown", on_escape.as_ref().unchecked_ref());
    });

    view! {
        <section
            class="ocean-computers"
            role="dialog"
            aria-modal="true"
            aria-label="Computers"
        >
            <header class="ocean-computers__header">
                <Show when=move || focused_id.get().is_some()>
                    <button
                        class="ocean-computers__icon-button"
                        type="button"
                        aria-label="all computers"
                        on:click=move |_| set_focus(None)
                    >"←"</button>
                </Show>
                <strong class="ocean-computers__title">
                    {move || focused_id.get().map(|id| box_title(&id)).unwrap_or_else(|| "Computers".into())}
                </strong>
                <div class="ocean-computers__actions">
                    <Show when=move || focused_id.get().is_some()>
                        <span class="ocean-computers__status" class:is-operator=move || focused_control.get()>
                            {move || if focused_control.get() { "Operator" } else { "Agent" }}
                        </span>
                        <button
                            class="ocean-computers__control"
                            type="button"
                            disabled=move || busy.get()
                            on:click=move |_| control(!holding.get_untracked())
                        >
                            {move || if holding.get() { "Hand back" } else { "Take over" }}
                        </button>
                    </Show>
                    <button
                        class="ocean-computers__icon-button"
                        type="button"
                        aria-label="close Computers"
                        on:click=move |_| open.set(false)
                    >"✕"</button>
                </div>
            </header>

            <Show when=move || state.with(|s| s.control_error.is_some() || s.list_error.is_some())>
                <p class="ocean-computers__error" role="alert">
                    {move || state.with(|s| s.control_error.clone().or_else(|| s.list_error.clone()))}
                </p>
            </Show>

            <Show
                when=move || focused_id.get().is_some()
                fallback=move || view! {
                    <Show when=move || state.with(|s| s.loaded && s.boxes.is_empty())>
                        <p class="ocean-computers__empty">"No computers running."</p>
                    </Show>
                    <div class="ocean-computers__grid">
                        <For
                            each=move || state.with(|s| s.boxes.clone())
                            key=|b| (b.id.clone(), b.vnc_view_url.clone())
                            children=move |b| {
                                let id = b.id.clone();
                                let phone = b.kind == BoxKind::Phone;
                                let id_for_status = id.clone();
                                let id_for_click = id.clone();
                                let src = frame_src(&b.vnc_view_url);
                                let operator = Memo::new(move |_| state.with(|s| {
                                    s.boxes.iter().any(|b| b.id == id_for_status && b.operator_control)
                                }));
                                let label = box_title(&id);
                                view! {
                                    <div class="ocean-computers__tile" class:is-phone=phone>
                                        {match src {
                                            Some(src) => view! {
                                                <iframe
                                                    class="ocean-computers__frame"
                                                    src=src
                                                    title=label.clone()
                                                    tabindex="-1"
                                                    sandbox=FRAME_SANDBOX
                                                    referrerpolicy="no-referrer"
                                                ></iframe>
                                            }.into_any(),
                                            None => view! { <div class="ocean-computers__frame is-missing"></div> }.into_any(),
                                        }}
                                        <button
                                            class="ocean-computers__open"
                                            type="button"
                                            on:click=move |_| set_focus(Some(id_for_click.clone()))
                                        >
                                            <span class="ocean-computers__name">{move || box_title(&id)}</span>
                                            <span class="ocean-computers__status" class:is-operator=operator>
                                                {move || if operator.get() { "Operator" } else { "Agent" }}
                                            </span>
                                        </button>
                                    </div>
                                }
                            }
                        />
                    </div>
                }
            >
                <div class="ocean-computers__focus" class:is-phone=move || focused_phone.get()>
                    {move || match focused_src.get() {
                        Some(src) => view! {
                            <iframe
                                class="ocean-computers__frame"
                                src=src
                                sandbox=FRAME_SANDBOX
                                referrerpolicy="no-referrer"
                                title=move || focused_id.get().map(|id| box_title(&id)).unwrap_or_default()
                            ></iframe>
                        }.into_any(),
                        None => view! { <div class="ocean-computers__frame is-missing"></div> }.into_any(),
                    }}
                </div>
            </Show>
        </section>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(id: &str, control: bool) -> BrowserBox {
        BrowserBox {
            id: id.into(),
            kind: BoxKind::Desktop,
            session_id: id.into(),
            vnc_view_url: format!("http://pool.test:6081/view.html#password={id}"),
            operator_control: control,
        }
    }

    #[test]
    fn list_parses_the_contract_and_drops_unaddressable_rows() {
        let body = r#"{"boxes":[
            {"session_id":"s1","vnc_view_url":"http://h:1/v#k","expires_at":"2026-12-21T10:00:00Z","operator_control":true,"operator_control_expires_at":"2026-12-21T10:02:00Z"},
            {"session_id":"  ","vnc_view_url":"http://h:2/v","operator_control":false,"operator_control_expires_at":null},
            {"session_id":"s2","vnc_view_url":"http://h:3/v","expires_at":1766311200,"operator_control":false,"operator_control_expires_at":null}
        ]}"#;
        let boxes = parse_boxes(body).unwrap();
        assert_eq!(
            boxes
                .iter()
                .map(|b| b.session_id.as_str())
                .collect::<Vec<_>>(),
            ["s1", "s2"]
        );
        assert!(boxes[0].operator_control);
        assert_eq!(boxes[0].vnc_view_url, "http://h:1/v#k");
        assert!(parse_boxes(r#"{"boxes":[]}"#).unwrap().is_empty());
        assert!(parse_boxes("{}").unwrap().is_empty());
        assert!(parse_boxes("not json").is_err());
    }

    #[test]
    fn a_phone_is_its_own_box_next_to_its_sessions_computer() {
        let body = r#"{"boxes":[
            {"id":"s1","kind":"desktop","session_id":"s1","vnc_view_url":"http://h:1/v","operator_control":false},
            {"id":"phone:s1","kind":"phone","session_id":"s1","vnc_view_url":"http://h:1/p","operator_control":false},
            {"id":"tv:s1","kind":"television","session_id":"s1","vnc_view_url":"http://h:1/t","operator_control":false}
        ]}"#;
        let boxes = parse_boxes(body).unwrap();
        assert_eq!(
            boxes
                .iter()
                .map(|b| (b.id.as_str(), b.kind))
                .collect::<Vec<_>>(),
            [
                ("s1", BoxKind::Desktop),
                ("phone:s1", BoxKind::Phone),
                // A kind this build does not know still shows, as a computer.
                ("tv:s1", BoxKind::Desktop)
            ]
        );
        // A daemon from before phones sends no id: the session id is used.
        let old =
            parse_boxes(r#"{"boxes":[{"session_id":"s9","vnc_view_url":"http://h/v"}]}"#).unwrap();
        assert_eq!((old[0].id.as_str(), old[0].kind), ("s9", BoxKind::Desktop));
        assert_eq!(box_label("Research", BoxKind::Phone), "Research (phone)");
        assert_eq!(box_label("Research", BoxKind::Desktop), "Research");
        assert_eq!(
            takeover_url("", "phone:s1"),
            "/v1/browser/boxes/phone%3As1/takeover"
        );

        // Taking the phone over holds the phone only; the daemon's answer
        // names the box by id while its session id is the plain session.
        let phone_answer = |control: bool| -> ControlReply {
            let link = if control {
                r#","vnc_url":"http://h:1/pc#k""#
            } else {
                ""
            };
            serde_json::from_str(&format!(
                r#"{{"id":"phone:s1","kind":"phone","session_id":"s1","operator_control":{control}{link}}}"#
            ))
            .unwrap()
        };
        let mut state = ComputersState::default();
        state.listed(0, Ok(boxes.clone()));
        assert_eq!(state.focus(Some("phone:s1".into())), None);
        assert_eq!(state.focused_frame().as_deref(), Some("http://h:1/p"));
        assert!(state.begin_control("phone:s1"));
        assert_eq!(
            state.control_finished("phone:s1", Ok(phone_answer(true)), 0.0),
            None
        );
        assert_eq!(state.held.as_deref(), Some("phone:s1"));
        assert_eq!(state.focused_frame().as_deref(), Some("http://h:1/pc#k"));
        assert!(!state.boxes[0].operator_control && state.boxes[1].operator_control);

        // The control link came from the takeover answer alone, and a refresh
        // the daemon refuses (lapsed) drops both the hold and the link.
        let ticket = state.heartbeat_started(HEARTBEAT_MS);
        state.heartbeat_finished(ticket, "phone:s1", Err(LAPSED.into()));
        assert_eq!(state.held, None);
        assert_eq!(state.focused_frame().as_deref(), Some("http://h:1/p"));
        assert_eq!(state.control_error, None);

        // The same answer is not accepted for the session's computer.
        let mut other = ComputersState::default();
        other.listed(0, Ok(vec![boxed("s1", false)]));
        other.focus(Some("s1".into()));
        assert!(other.begin_control("s1"));
        other.control_finished("s1", Ok(phone_answer(true)), 0.0);
        assert_eq!(other.held, None);
        assert_eq!(
            other.control_error.as_deref(),
            Some("Daemon answered for another computer")
        );

        // A phone grant that answers after the operator left is handed back
        // by the phone's own id; leaving a held phone hands it back too.
        let mut left = ComputersState::default();
        left.listed(0, Ok(boxes));
        left.focus(Some("phone:s1".into()));
        assert!(left.begin_control("phone:s1"));
        left.focus(Some("s1".into()));
        assert_eq!(
            left.control_finished("phone:s1", Ok(phone_answer(true)), 0.0)
                .as_deref(),
            Some("phone:s1")
        );
        assert_eq!(left.held, None);
        left.focus(Some("phone:s1".into()));
        assert!(left.begin_control("phone:s1"));
        left.control_finished("phone:s1", Ok(phone_answer(true)), 0.0);
        assert_eq!(left.focus(None), Some("phone:s1".into()));
    }

    #[test]
    fn every_frame_is_sandboxed_and_sends_no_referrer() {
        // Phone and desktop tiles share these frames; a new frame without the
        // sandbox would let a pool page navigate the Surface window.
        let view = include_str!("computers.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let frames = view.matches("<iframe").count();
        assert!(frames >= 2, "grid and focus frames");
        assert_eq!(view.matches("sandbox=FRAME_SANDBOX").count(), frames);
        assert_eq!(
            view.matches(r#"referrerpolicy="no-referrer""#).count(),
            frames
        );
        assert!(!FRAME_SANDBOX.contains("allow-top-navigation"));
        assert!(!FRAME_SANDBOX.contains("allow-popups"));
    }

    #[test]
    fn only_http_frames_render() {
        assert_eq!(frame_src(" https://h/x#k "), Some("https://h/x#k".into()));
        assert_eq!(frame_src("HTTP://h/x"), Some("HTTP://h/x".into()));
        for bad in [
            "javascript:alert(1)",
            "data:text/html,x",
            "",
            "/relative",
            "file:///etc",
        ] {
            assert_eq!(frame_src(bad), None, "{bad}");
        }
    }

    #[test]
    fn takeover_url_keeps_the_session_id_in_one_segment() {
        assert_eq!(
            takeover_url("http://127.0.0.1:4780/", "a/b?c"),
            "http://127.0.0.1:4780/v1/browser/boxes/a%2Fb%3Fc/takeover"
        );
        assert_eq!(boxes_url(""), "/v1/browser/boxes");
    }

    /// The interactive link a takeover answer carries for `id`.
    fn link(id: &str) -> String {
        format!("http://pool.test:6081/vnc.html#password=ctl-{id}")
    }

    /// The daemon's answer: a granted takeover carries the control link.
    fn answer(id: &str, control: bool) -> Result<ControlReply, String> {
        Ok(ControlReply {
            id: None,
            session_id: id.into(),
            operator_control: control,
            vnc_url: control.then(|| link(id)),
        })
    }

    /// Two boxes listed, `s1` focused.
    fn focused_on_s1() -> ComputersState {
        let mut state = ComputersState::default();
        state.listed(0, Ok(vec![boxed("s1", false), boxed("s2", false)]));
        assert_eq!(state.focus(Some("s1".into())), None);
        state
    }

    /// `s1` taken over at `now`.
    fn holding_s1(now: f64) -> ComputersState {
        let mut state = focused_on_s1();
        assert!(state.begin_control("s1"));
        state.control_finished("s1", answer("s1", true), now);
        state
    }

    #[test]
    fn take_over_then_hand_back_follows_the_daemon_answers() {
        let mut state = focused_on_s1();
        assert_eq!(
            state.focused_frame(),
            frame_src(&state.boxes[0].vnc_view_url)
        );

        assert!(state.begin_control("s1"));
        assert!(!state.begin_control("s1"), "one call at a time");
        state.control_finished("s1", answer("s1", true), 1_000.0);
        assert!(state.focused_box().unwrap().operator_control);
        assert!(state.holds_focused());
        assert_eq!(state.focused_frame(), Some(link("s1")));
        assert!(!state.boxes[1].operator_control);

        assert!(state.begin_control("s1"));
        state.control_finished("s1", answer("s1", false), 2_000.0);
        assert!(!state.focused_box().unwrap().operator_control);
        assert!(!state.holds_focused());
        assert_eq!(state.held, None);
        assert_eq!(
            state.focused_frame(),
            frame_src(&state.boxes[0].vnc_view_url)
        );
        assert_eq!(state.pending, None);
        assert_eq!(state.control_error, None);
    }

    #[test]
    fn a_box_controlled_elsewhere_is_watched_not_driven() {
        let mut state = ComputersState::default();
        state.listed(0, Ok(vec![boxed("s1", true)]));
        state.focus(Some("s1".into()));
        assert!(!state.holds_focused());
        assert_eq!(
            state.focused_frame(),
            frame_src(&state.boxes[0].vnc_view_url)
        );
        assert_eq!(state.heartbeat_due(1e12), None);
        assert_eq!(state.focus(None), None, "nothing of ours to hand back");
    }

    #[test]
    fn a_failed_call_keeps_the_prior_view_and_shows_the_error() {
        let mut state = focused_on_s1();
        let before = state.boxes.clone();

        assert!(state.begin_control("s1"));
        state.control_finished(
            "s1",
            Err(reply_error(409, r#"{"error":"box expired"}"#)),
            0.0,
        );
        assert_eq!(state.boxes, before);
        assert_eq!(state.focused.as_deref(), Some("s1"));
        assert_eq!(state.held, None);
        assert_eq!(state.control_error.as_deref(), Some("box expired"));
        assert_eq!(state.pending, None);

        // A reply naming another computer changes nothing either.
        assert!(state.begin_control("s1"));
        state.control_finished("s1", answer("s9", true), 0.0);
        assert_eq!(state.boxes, before);
        assert_eq!(state.held, None);
        assert!(state.control_error.is_some());

        // A failed hand back keeps control and the interactive frame.
        let mut state = holding_s1(0.0);
        assert!(state.begin_control("s1"));
        state.control_finished("s1", Err("daemon unreachable".into()), 1.0);
        assert!(state.holds_focused());
        assert_eq!(state.focused_frame(), Some(link("s1")));
        assert_eq!(state.control_error.as_deref(), Some("daemon unreachable"));

        // Moving focus clears a stale error.
        state.focus(None);
        assert_eq!(state.control_error, None);
    }

    #[test]
    fn heartbeat_runs_every_45s_while_held_and_stops_on_hand_back() {
        let mut state = holding_s1(10_000.0);
        assert_eq!(state.heartbeat_due(10_000.0 + 44_999.0), None);
        assert_eq!(state.heartbeat_due(55_000.0).as_deref(), Some("s1"));

        let ticket = state.heartbeat_started(55_000.0);
        assert_eq!(
            state.heartbeat_due(200_000.0),
            None,
            "one in flight at a time"
        );
        state.heartbeat_finished(ticket, "s1", answer("s1", true));
        assert!(state.holds_focused());
        assert_eq!(state.control_error, None);
        assert_eq!(state.heartbeat_due(99_999.0), None);
        assert_eq!(state.heartbeat_due(100_000.0).as_deref(), Some("s1"));

        // No heartbeat while a take over / hand back call is in flight.
        assert!(state.begin_control("s1"));
        assert_eq!(state.heartbeat_due(1e12), None);
        state.control_finished("s1", answer("s1", false), 100_000.0);
        assert_eq!(state.heartbeat_due(1e12), None, "stopped after hand back");
    }

    #[test]
    fn a_heartbeat_overtaken_by_hand_back_cannot_retake_control() {
        let mut state = holding_s1(0.0);
        let ticket = state.heartbeat_started(45_000.0);
        assert!(state.begin_control("s1"));
        state.control_finished("s1", answer("s1", false), 45_100.0);
        state.heartbeat_finished(ticket, "s1", answer("s1", true));
        assert_eq!(state.held, None);
        assert_eq!(state.heartbeat_due(1e12), None);
    }

    #[test]
    fn a_failed_heartbeat_shows_the_error_and_falls_back_to_the_view_frame() {
        let mut state = holding_s1(0.0);
        let ticket = state.heartbeat_started(45_000.0);
        state.heartbeat_finished(ticket, "s1", Err("operator credential unavailable".into()));
        assert_eq!(state.held, None);
        assert!(!state.holds_focused());
        assert_eq!(
            state.focused_frame(),
            frame_src(&state.boxes[0].vnc_view_url)
        );
        assert_eq!(
            state.control_error.as_deref(),
            Some("operator credential unavailable")
        );
        assert_eq!(state.heartbeat_due(1e12), None);

        // The daemon refusing to extend counts as lost control too.
        let mut state = holding_s1(0.0);
        let ticket = state.heartbeat_started(45_000.0);
        state.heartbeat_finished(ticket, "s1", answer("s1", false));
        assert_eq!(state.held, None);
        assert!(state.control_error.is_some());
    }

    #[test]
    fn leaving_or_unmounting_hands_back_the_held_box_once() {
        // Back to the grid.
        let mut state = holding_s1(0.0);
        assert_eq!(state.focus(None).as_deref(), Some("s1"));
        assert_eq!(state.held, None);
        assert_eq!(state.heartbeat_due(1e12), None);
        assert_eq!(state.release_on_close(), None, "already handed back");

        // Straight to another box.
        let mut state = holding_s1(0.0);
        assert_eq!(state.focus(Some("s2".into())).as_deref(), Some("s1"));

        // Re-focusing the held box keeps it.
        let mut state = holding_s1(0.0);
        assert_eq!(state.focus(Some("s1".into())), None);
        assert!(state.holds_focused());

        // Close / unmount.
        let mut state = holding_s1(0.0);
        assert_eq!(state.release_on_close().as_deref(), Some("s1"));
        assert_eq!(state.release_on_close(), None);
        assert_eq!(focused_on_s1().release_on_close(), None);
    }

    #[test]
    fn the_control_link_comes_only_from_the_takeover_answer_and_is_never_kept() {
        let reply: ControlReply = serde_json::from_str(
            r#"{"session_id":"s1","operator_control":true,"vnc_url":"http://h:9/vnc#k","expires_at":"2026-12-21T10:02:00Z"}"#,
        )
        .unwrap();
        assert_eq!(reply.vnc_url.as_deref(), Some("http://h:9/vnc#k"));

        let mut state = holding_s1(0.0);
        assert_eq!(state.focused_frame(), Some(link("s1")));

        // A heartbeat may rotate the link; one without a link keeps it.
        let ticket = state.heartbeat_started(45_000.0);
        state.heartbeat_finished(
            ticket,
            "s1",
            Ok(ControlReply {
                vnc_url: Some("http://pool.test:6081/vnc.html#password=rotated".into()),
                ..answer("s1", true).unwrap()
            }),
        );
        assert_eq!(
            state.focused_frame().as_deref(),
            Some("http://pool.test:6081/vnc.html#password=rotated")
        );
        let ticket = state.heartbeat_started(90_000.0);
        state.heartbeat_finished(
            ticket,
            "s1",
            Ok(ControlReply {
                vnc_url: None,
                ..answer("s1", true).unwrap()
            }),
        );
        assert!(state.focused_frame().unwrap().ends_with("rotated"));

        // Hand back drops it: the view link returns and nothing is cached.
        assert!(state.begin_control("s1"));
        assert_eq!(
            state.control_finished("s1", answer("s1", false), 100_000.0),
            None
        );
        assert_eq!(state.control_url, None);
        assert_eq!(
            state.focused_frame(),
            frame_src(&state.boxes[0].vnc_view_url)
        );

        // Leaving and closing drop it too.
        let mut state = holding_s1(0.0);
        state.focus(None);
        assert_eq!(state.control_url, None);
        let mut state = holding_s1(0.0);
        state.release_on_close();
        assert_eq!(state.control_url, None);
        assert_eq!(
            state.focused_frame(),
            frame_src(&state.boxes[0].vnc_view_url)
        );

        // A failed heartbeat drops it.
        let mut state = holding_s1(0.0);
        let ticket = state.heartbeat_started(45_000.0);
        state.heartbeat_finished(ticket, "s1", Err("gone".into()));
        assert_eq!(state.control_url, None);
    }

    #[test]
    fn control_granted_without_a_usable_link_is_handed_back_at_once() {
        for vnc_url in [None, Some("javascript:alert(1)".to_string())] {
            let mut state = focused_on_s1();
            assert!(state.begin_control("s1"));
            let release = state.control_finished(
                "s1",
                Ok(ControlReply {
                    id: None,
                    session_id: "s1".into(),
                    operator_control: true,
                    vnc_url,
                }),
                0.0,
            );
            assert_eq!(release.as_deref(), Some("s1"));
            assert_eq!(state.held, None);
            assert_eq!(state.heartbeat_due(1e12), None);
            assert!(state.control_error.is_some());
            assert_eq!(
                state.focused_frame(),
                frame_src(&state.boxes[0].vnc_view_url)
            );
        }
    }

    #[test]
    fn a_grant_that_answers_after_the_operator_left_is_handed_straight_back() {
        for next in [None, Some("s2".to_string())] {
            let mut state = focused_on_s1();
            assert!(state.begin_control("s1"));
            // Escape / back / another tile while the POST is in flight.
            assert_eq!(state.focus(next.clone()), None, "nothing held yet");
            assert_eq!(
                state
                    .control_finished("s1", answer("s1", true), 0.0)
                    .as_deref(),
                Some("s1")
            );
            assert_eq!(state.held, None);
            assert_eq!(state.control_url, None);
            assert_eq!(state.heartbeat_due(1e12), None);
            assert!(!state.boxes[0].operator_control);
            assert_eq!(state.control_error, None);
        }
        // Coming back to the same box before the answer keeps the grant.
        let mut state = focused_on_s1();
        assert!(state.begin_control("s1"));
        state.focus(None);
        state.focus(Some("s1".into()));
        assert_eq!(state.control_finished("s1", answer("s1", true), 0.0), None);
        assert!(state.holds_focused());
    }

    #[test]
    fn a_take_over_that_answers_after_unmount_is_handed_back() {
        assert!(orphaned_grant(Control::Take, &answer("s1", true)));
        assert!(!orphaned_grant(Control::Take, &answer("s1", false)));
        assert!(!orphaned_grant(Control::Take, &Err("x".into())));
        assert!(!orphaned_grant(Control::HandBack, &answer("s1", false)));
        assert!(!orphaned_grant(Control::Refresh, &answer("s1", true)));
    }

    #[test]
    fn heartbeats_are_refresh_only_and_a_409_means_lapsed() {
        assert_eq!(REFRESH_BODY, r#"{"refresh":true}"#);
        assert_eq!(Control::Take.kind(), "browser_takeover");
        assert_eq!(Control::Refresh.kind(), "browser_takeover_refresh");
        assert_eq!(Control::HandBack.kind(), "browser_hand_back");
        let lapsed = r#"{"ok":false,"error":"takeover_lapsed"}"#;
        assert_eq!(
            control_reply(Control::Refresh, 409, lapsed),
            Err(LAPSED.to_string())
        );
        assert_eq!(
            control_reply(Control::Take, 409, r#"{"error":"busy"}"#),
            Err("busy".to_string())
        );
        assert_eq!(
            control_reply(Control::Refresh, 503, "operator credential unavailable"),
            Err("operator credential unavailable".to_string())
        );
        assert_eq!(
            control_reply(
                Control::Refresh,
                200,
                r#"{"session_id":"s1","operator_control":true,"vnc_url":"http://h/v#k","expires_at":"x"}"#
            )
            .unwrap()
            .vnc_url
            .as_deref(),
            Some("http://h/v#k")
        );
    }

    #[test]
    fn a_hand_back_from_another_view_drops_ours_quietly_on_the_next_refresh() {
        let mut state = holding_s1(0.0);
        let ticket = state.heartbeat_started(45_000.0);
        state.heartbeat_finished(ticket, "s1", Err(LAPSED.into()));
        assert_eq!(state.held, None);
        assert_eq!(state.control_url, None);
        assert_eq!(state.control_error, None, "no error noise");
        assert_eq!(
            state.focused_frame(),
            frame_src(&state.boxes[0].vnc_view_url)
        );
        assert_eq!(state.heartbeat_due(1e12), None);
    }

    #[test]
    fn a_hold_not_confirmed_for_105s_lapses_locally_instead_of_refreshing() {
        // Asleep through every heartbeat: wake at 104.999s still refreshes,
        // at 105s it drops without sending anything.
        let mut state = holding_s1(0.0);
        state.expire_if_lapsed(104_999.0);
        assert_eq!(state.heartbeat_due(104_999.0).as_deref(), Some("s1"));
        assert_eq!(state.heartbeat_due(105_000.0), None);
        state.expire_if_lapsed(105_000.0);
        assert_eq!(state.held, None);
        assert_eq!(state.control_url, None);
        assert_eq!(
            state.focused_frame(),
            frame_src(&state.boxes[0].vnc_view_url)
        );

        // A confirmed refresh moves the window to its start time.
        let mut state = holding_s1(0.0);
        let ticket = state.heartbeat_started(45_000.0);
        state.heartbeat_finished(ticket, "s1", answer("s1", true));
        state.expire_if_lapsed(149_999.0);
        assert!(state.holds_focused());
        state.expire_if_lapsed(150_000.0);
        assert_eq!(state.held, None);

        // An unanswered refresh does not; its late answer is ignored.
        let mut state = holding_s1(0.0);
        let ticket = state.heartbeat_started(45_000.0);
        state.expire_if_lapsed(105_000.0);
        state.heartbeat_finished(ticket, "s1", answer("s1", true));
        assert_eq!(state.held, None);
    }

    #[test]
    fn a_list_read_older_than_a_control_call_is_ignored() {
        let mut state = ComputersState::default();
        state.listed(state.poll_ticket(), Ok(vec![boxed("s1", false)]));
        state.focus(Some("s1".into()));

        let stale = state.poll_ticket();
        assert!(state.begin_control("s1"));
        state.control_finished("s1", answer("s1", true), 0.0);
        state.listed(stale, Ok(vec![boxed("s1", false)]));
        assert!(state.holds_focused());

        state.listed(state.poll_ticket(), Ok(vec![boxed("s1", true)]));
        assert!(state.holds_focused());

        // A fresh list showing the box released (daemon expiry) drops it.
        state.listed(state.poll_ticket(), Ok(vec![boxed("s1", false)]));
        assert_eq!(state.held, None);
        assert_eq!(
            state.focused_frame(),
            frame_src(&state.boxes[0].vnc_view_url)
        );
    }

    #[test]
    fn list_errors_keep_the_last_boxes_and_a_vanished_box_closes_its_focus() {
        let mut state = ComputersState::default();
        state.listed(0, Ok(vec![boxed("s1", true)]));
        state.focus(Some("s1".into()));
        state.listed(0, Err("Daemon unreachable".into()));
        assert_eq!(state.boxes.len(), 1);
        assert_eq!(state.list_error.as_deref(), Some("Daemon unreachable"));

        state.listed(0, Ok(vec![]));
        assert!(state.loaded);
        assert_eq!(state.list_error, None);
        assert_eq!(state.focused, None);
    }

    #[test]
    fn errors_read_plainly() {
        assert_eq!(reply_error(502, "daemon unreachable"), "daemon unreachable");
        assert_eq!(
            reply_error(404, r#"{"ok":false,"error":"no such box"}"#),
            "no such box"
        );
        assert_eq!(reply_error(500, ""), "HTTP 500");
        assert_eq!(reply_error(500, r#"{"ok":false}"#), "HTTP 500");
        assert_eq!(reply_error(500, &"x".repeat(300)), "HTTP 500");
    }
}
