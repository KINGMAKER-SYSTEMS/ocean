//! Computers — every agent's own computer, watched at once.
//!
//! Renders the daemon's browser-pool boxes (`GET /v1/browser/boxes`) as a grid
//! of view-only noVNC frames. Opening one shows it large; Take over asks the
//! daemon for operator control (`POST /v1/browser/boxes/{id}/takeover`) and
//! only then swaps the frame to the interactive URL. Hand back
//! (`DELETE .../takeover`) swaps it back. The daemon owns control state: a
//! failed call leaves the view exactly as it was and shows the error.
//!
//! The list is polled while the view is mounted; the daemon pushes no box
//! events. Both noVNC URLs carry their secret in the fragment, so they are
//! never logged.

use gloo_net::http::{Request, RequestBuilder};
use gloo_timers::future::TimeoutFuture;
use leptos::prelude::*;
use serde::Deserialize;
use wasm_bindgen::{closure::Closure, JsCast};
use wasm_bindgen_futures::spawn_local;

use crate::daemon::{encode_path_segment, Daemon};

const BOXES_PATH: &str = "/v1/browser/boxes";
const POLL_MS: u32 = 4_000;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct BrowserBox {
    pub session_id: String,
    #[serde(default)]
    pub vnc_url: String,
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
    pub session_id: String,
    pub operator_control: bool,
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

/// Grid tiles always watch. Only the focused box under operator control gets
/// the interactive URL.
pub(crate) fn frame_for(b: &BrowserBox, focused: bool) -> Option<String> {
    if focused && b.operator_control {
        frame_src(&b.vnc_url)
    } else {
        frame_src(&b.vnc_view_url)
    }
}

fn boxes_url(base: &str) -> String {
    format!("{}{BOXES_PATH}", base.trim_end_matches('/'))
}

fn takeover_url(base: &str, session_id: &str) -> String {
    format!(
        "{}/v1/browser/boxes/{}/takeover",
        base.trim_end_matches('/'),
        encode_path_segment(session_id)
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
    /// Bumped whenever a control call starts or ends, so a list read that
    /// began before it cannot undo the daemon's newer answer.
    control_seq: u64,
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
                    .is_some_and(|id| !self.boxes.iter().any(|b| &b.session_id == id))
                {
                    self.focused = None;
                    self.control_error = None;
                }
            }
            Err(error) => self.list_error = Some(error),
        }
    }

    pub fn focus(&mut self, session_id: Option<String>) {
        self.focused = session_id;
        self.control_error = None;
    }

    pub fn focused_box(&self) -> Option<&BrowserBox> {
        let id = self.focused.as_ref()?;
        self.boxes.iter().find(|b| &b.session_id == id)
    }

    /// Start a control call for `session_id`; `false` while one is in flight.
    pub fn begin_control(&mut self, session_id: &str) -> bool {
        if self.pending.is_some() {
            return false;
        }
        self.pending = Some(session_id.to_string());
        self.control_error = None;
        self.control_seq = self.control_seq.wrapping_add(1);
        true
    }

    pub fn control_finished(&mut self, session_id: &str, result: Result<ControlReply, String>) {
        self.pending = None;
        self.control_seq = self.control_seq.wrapping_add(1);
        match result {
            Ok(reply) if reply.session_id == session_id => {
                if let Some(b) = self.boxes.iter_mut().find(|b| b.session_id == session_id) {
                    b.operator_control = reply.operator_control;
                }
            }
            Ok(_) => self.control_error = Some("Daemon answered for another computer".into()),
            Err(error) => self.control_error = Some(error),
        }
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

async fn set_control(base: &str, session_id: &str, take: bool) -> Result<ControlReply, String> {
    let url = takeover_url(base, session_id);
    let request = if take {
        Request::post(&url)
    } else {
        Request::delete(&url)
    };
    let body = read_reply(request).await?;
    serde_json::from_str(&body).map_err(|_| "Unreadable takeover reply".to_string())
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
        let url = base.get_untracked();
        spawn_local(async move {
            let result = set_control(&url, &id, take).await;
            let _ = state.try_update(|s| s.control_finished(&id, result));
        });
    };

    let focused_id =
        Memo::new(move |_| state.with(|s| s.focused_box().map(|b| b.session_id.clone())));
    let focused_src =
        Memo::new(move |_| state.with(|s| s.focused_box().and_then(|b| frame_for(b, true))));
    let focused_control =
        Memo::new(move |_| state.with(|s| s.focused_box().is_some_and(|b| b.operator_control)));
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
                state.update(|s| s.focus(None));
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
                        on:click=move |_| state.update(|s| s.focus(None))
                    >"←"</button>
                </Show>
                <strong class="ocean-computers__title">
                    {move || focused_id.get().map(|id| title_of(&id)).unwrap_or_else(|| "Computers".into())}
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
                            on:click=move |_| control(!focused_control.get_untracked())
                        >
                            {move || if focused_control.get() { "Hand back" } else { "Take over" }}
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
                            key=|b| (b.session_id.clone(), b.vnc_view_url.clone())
                            children=move |b| {
                                let id = b.session_id.clone();
                                let id_for_status = id.clone();
                                let id_for_click = id.clone();
                                let src = frame_for(&b, false);
                                let operator = Memo::new(move |_| state.with(|s| {
                                    s.boxes.iter().any(|b| b.session_id == id_for_status && b.operator_control)
                                }));
                                let label = title_of(&id);
                                view! {
                                    <div class="ocean-computers__tile">
                                        {match src {
                                            Some(src) => view! {
                                                <iframe class="ocean-computers__frame" src=src title=label.clone() tabindex="-1"></iframe>
                                            }.into_any(),
                                            None => view! { <div class="ocean-computers__frame is-missing"></div> }.into_any(),
                                        }}
                                        <button
                                            class="ocean-computers__open"
                                            type="button"
                                            on:click=move |_| state.update(|s| s.focus(Some(id_for_click.clone())))
                                        >
                                            <span class="ocean-computers__name">{move || title_of(&id)}</span>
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
                <div class="ocean-computers__focus">
                    {move || match focused_src.get() {
                        Some(src) => view! {
                            <iframe
                                class="ocean-computers__frame"
                                src=src
                                title=move || focused_id.get().map(|id| title_of(&id)).unwrap_or_default()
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
            session_id: id.into(),
            vnc_url: format!("http://pool.test:6081/vnc.html#password={id}"),
            vnc_view_url: format!("http://pool.test:6081/view.html#password={id}"),
            operator_control: control,
        }
    }

    #[test]
    fn list_parses_the_contract_and_drops_unaddressable_rows() {
        let body = r#"{"boxes":[
            {"session_id":"s1","vnc_url":"http://h:1/a#k","vnc_view_url":"http://h:1/v#k","expires_at":"2026-12-21T10:00:00Z","operator_control":true},
            {"session_id":"  ","vnc_url":"http://h:2/a","vnc_view_url":"http://h:2/v","operator_control":false},
            {"session_id":"s2","vnc_url":"http://h:3/a","vnc_view_url":"http://h:3/v","expires_at":1766311200,"operator_control":false}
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
        assert_eq!(boxes[0].vnc_url, "http://h:1/a#k");
        assert!(parse_boxes(r#"{"boxes":[]}"#).unwrap().is_empty());
        assert!(parse_boxes("{}").unwrap().is_empty());
        assert!(parse_boxes("not json").is_err());
    }

    #[test]
    fn only_http_frames_render_and_only_a_focused_controlled_box_is_interactive() {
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
        let watched = boxed("s1", false);
        let held = boxed("s1", true);
        assert_eq!(frame_for(&watched, true), frame_src(&watched.vnc_view_url));
        assert_eq!(frame_for(&held, false), frame_src(&held.vnc_view_url));
        assert_eq!(frame_for(&held, true), frame_src(&held.vnc_url));
    }

    #[test]
    fn takeover_url_keeps_the_session_id_in_one_segment() {
        assert_eq!(
            takeover_url("http://127.0.0.1:4780/", "a/b?c"),
            "http://127.0.0.1:4780/v1/browser/boxes/a%2Fb%3Fc/takeover"
        );
        assert_eq!(boxes_url(""), "/v1/browser/boxes");
    }

    #[test]
    fn take_over_then_hand_back_follows_the_daemon_answers() {
        let mut state = ComputersState::default();
        state.listed(0, Ok(vec![boxed("s1", false), boxed("s2", false)]));
        state.focus(Some("s1".into()));

        assert!(state.begin_control("s1"));
        assert!(!state.begin_control("s1"), "one call at a time");
        state.control_finished(
            "s1",
            Ok(ControlReply {
                session_id: "s1".into(),
                operator_control: true,
            }),
        );
        let focused = state.focused_box().unwrap();
        assert!(focused.operator_control);
        assert_eq!(frame_for(focused, true), frame_src(&focused.vnc_url));
        assert!(!state.boxes[1].operator_control);

        assert!(state.begin_control("s1"));
        state.control_finished(
            "s1",
            Ok(ControlReply {
                session_id: "s1".into(),
                operator_control: false,
            }),
        );
        let focused = state.focused_box().unwrap();
        assert!(!focused.operator_control);
        assert_eq!(frame_for(focused, true), frame_src(&focused.vnc_view_url));
        assert_eq!(state.pending, None);
        assert_eq!(state.control_error, None);
    }

    #[test]
    fn a_failed_call_keeps_the_prior_view_and_shows_the_error() {
        let mut state = ComputersState::default();
        state.listed(0, Ok(vec![boxed("s1", false)]));
        state.focus(Some("s1".into()));
        let before = state.boxes.clone();

        assert!(state.begin_control("s1"));
        state.control_finished("s1", Err(reply_error(409, r#"{"error":"box expired"}"#)));
        assert_eq!(state.boxes, before);
        assert_eq!(state.focused.as_deref(), Some("s1"));
        assert_eq!(state.control_error.as_deref(), Some("box expired"));
        assert_eq!(state.pending, None);

        // A reply naming another computer changes nothing either.
        assert!(state.begin_control("s1"));
        state.control_finished(
            "s1",
            Ok(ControlReply {
                session_id: "s9".into(),
                operator_control: true,
            }),
        );
        assert_eq!(state.boxes, before);
        assert!(state.control_error.is_some());

        // Moving focus clears a stale error.
        state.focus(None);
        assert_eq!(state.control_error, None);
    }

    #[test]
    fn a_list_read_older_than_a_control_call_is_ignored() {
        let mut state = ComputersState::default();
        state.listed(state.poll_ticket(), Ok(vec![boxed("s1", false)]));
        state.focus(Some("s1".into()));

        let stale = state.poll_ticket();
        assert!(state.begin_control("s1"));
        state.control_finished(
            "s1",
            Ok(ControlReply {
                session_id: "s1".into(),
                operator_control: true,
            }),
        );
        state.listed(stale, Ok(vec![boxed("s1", false)]));
        assert!(state.focused_box().unwrap().operator_control);

        state.listed(state.poll_ticket(), Ok(vec![boxed("s1", true)]));
        assert!(state.focused_box().unwrap().operator_control);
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
