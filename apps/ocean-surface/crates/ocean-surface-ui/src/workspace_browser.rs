//! Workspace Browser pane — live-streams the agent daemon's Chrome over the
//! `GET /v1/browser/screencast` SSE endpoint (web_sys::EventSource) and forwards
//! pointer/keyboard input back through `POST /v1/browser/input`.
//!
//! The WorkspacePane mounts this inside its Browser tab on every host. The
//! component is host-agnostic (the daemon URL is absolute, same as every other
//! daemon fetch).
//!
//! ## Screencast contract (daemon side)
//! The SSE stream emits named events:
//!   • `frame`  — data `{b64, w, h, ts}`: one JPEG frame; we paint the latest
//!     into `<img class="workspace-browser__frame">`.
//!   • `status` — data `{state:"no-browser"}`: no live agent browser yet; we
//!     show an empty state and KEEP the connection open (the daemon polls its
//!     browser registry and starts emitting frames once one appears).
//!
//! ## Input contract (daemon side)
//! `POST /v1/browser/input` takes `{kind, x?, y?, delta_y?, key?, text?}` and
//! dispatches into the agent's Chrome over CDP. Coordinates are in FRAME pixel
//! space; we map from the overlay's rendered rect (which sits exactly over the
//! image) using the last reported `{w, h}` — see [`map_point_to_frame`], a pure
//! fn with unit tests covering offset, non-square aspect, and degenerate sizes.
//! Keydowns route through [`key_forward_decision`], likewise pure and unit
//! tested: printable scalars type, the daemon's accepted named keys forward,
//! Escape releases focus, and everything else (host chords, bare modifiers,
//! keys the daemon rejects) keeps its default behavior.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use gloo_net::http::Request;
use gloo_timers::future::TimeoutFuture;
use leptos::prelude::*;
use serde_json::{json, Value};
use wasm_bindgen::{closure::Closure, JsCast};
use wasm_bindgen_futures::spawn_local;
use web_sys::{EventSource, MessageEvent};

use crate::daemon::Daemon;

/// `GET` SSE endpoint — the daemon's live screencast of the agent's Chrome.
const SCREENCAST_PATH: &str = "/v1/browser/screencast";
/// `POST` endpoint — forwards a single pointer/keyboard event into the agent's
/// Chrome via CDP.
const INPUT_PATH: &str = "/v1/browser/input";

/// Initial reconnect delay and the cap it doubles up to (ms). The native
/// EventSource auto-retries, but the screencast endpoint stays open across
/// no-browser periods, so on a real drop we reconnect ourselves with backoff.
const BACKOFF_START_MS: u32 = 1_000;
const BACKOFF_CAP_MS: u32 = 5_000;

// ─── pure coordinate mapping ─────────────────────────────────────────────

/// The rendered overlay rect in viewport (client) pixel space. A small struct
/// (not DomRect) so [`map_point_to_frame`] is pure and unit-testable with no
/// browser types.
#[derive(Clone, Copy, Debug, PartialEq)]
struct DisplayRect {
    left: f64,
    top: f64,
    width: f64,
    height: f64,
}

/// Map a pointer position (clientX/clientY, in display px) into the frame's
/// native pixel space using the image's rendered rect and the last reported
/// screencast `{w, h}`. Linear in each axis — the `<img>` is stretched to fill
/// its viewport, so the overlay rect equals the image rect. Returns `None` for
/// degenerate (zero) sizes so callers no-op instead of dividing by zero.
fn map_point_to_frame(
    point: (f64, f64),
    rect: DisplayRect,
    frame: (u32, u32),
) -> Option<(f64, f64)> {
    let (frame_w, frame_h) = frame;
    if rect.width <= 0.0 || rect.height <= 0.0 || frame_w == 0 || frame_h == 0 {
        return None;
    }
    let x = (point.0 - rect.left) * frame_w as f64 / rect.width;
    let y = (point.1 - rect.top) * frame_h as f64 / rect.height;
    Some((x, y))
}

// ─── pure keyboard routing ───────────────────────────────────────────────

/// What the overlay does with one keydown. The overlay forwards to the remote
/// browser only what the daemon can actually dispatch, and otherwise stays
/// out of the way — both keyboard trap (WCAG 2.1.2) and swallowed host
/// shortcuts (Cmd/Ctrl+C, Tab when unfocused, …) come from forwarding keys the
/// daemon rejects while `prevent_default`ing them anyway.
///
/// Escape releases focus. Resolved single-scalar text (including AltGraph and
/// macOS Option) is inserted; Cmd/Ctrl shortcuts and non-text Alt combinations
/// retain host behavior. Only unmodified daemon-supported named keys forward.
#[derive(Clone, Debug, PartialEq, Eq)]
enum KeyForward {
    Release,
    Type(char),
    Named(&'static str),
    Bypass,
}

/// Keys the daemon's `browser_stream.rs` `named_key_def` table accepts (see
/// `DAEMON_NAMED_KEYS_SYNC` in tests — that list and this one move together).
const DAEMON_NAMED_KEYS: [&str; 8] = [
    "Enter",
    "Backspace",
    "Tab",
    "Escape",
    "ArrowUp",
    "ArrowDown",
    "ArrowLeft",
    "ArrowRight",
];

#[derive(Clone, Copy, Debug, Default)]
struct KeyModifiers {
    meta: bool,
    ctrl: bool,
    alt: bool,
    alt_graph: bool,
    mac: bool,
}

fn key_forward_decision(key: &str, modifiers: KeyModifiers) -> KeyForward {
    if key == "Escape" {
        return KeyForward::Release;
    }
    // AltGraph may also report Ctrl+Alt. Do not mistake that layout state for
    // a shortcut, but never infer AltGraph from Ctrl+Alt alone.
    // Firefox can report Option as AltGraph on macOS; Control remains a
    // shortcut modifier there, including VoiceOver's Control+Option chords.
    if modifiers.meta || (modifiers.ctrl && (modifiers.mac || !modifiers.alt_graph)) {
        return KeyForward::Bypass;
    }
    let text_modifier = modifiers.alt_graph || (modifiers.mac && modifiers.alt);
    if modifiers.alt && !text_modifier {
        return KeyForward::Bypass;
    }
    if key.chars().count() == 1 {
        return KeyForward::Type(key.chars().next().expect("count() == 1"));
    }
    // Named keys cannot carry modifier semantics through the daemon's key API.
    // Dead/composing keys also stay local; they are not resolved scalar text.
    if modifiers.alt || modifiers.alt_graph || modifiers.ctrl {
        return KeyForward::Bypass;
    }
    match DAEMON_NAMED_KEYS.iter().find(|k| **k == key) {
        Some(&named) => KeyForward::Named(named),
        None => KeyForward::Bypass,
    }
}

// ─── component ───────────────────────────────────────────────────────────

/// Live browser pane for the workspace. Streams the daemon's screencast SSE and
/// forwards pointer/keyboard input. The caller (WorkspacePane's Browser tab)
/// gates mounting on `running_in_tauri()`; this component is itself host-agnostic.
#[component]
pub fn WorkspaceBrowser(daemon: Daemon) -> impl IntoView {
    let url = daemon.url;
    let frame_src = RwSignal::new(String::new());
    let frame_size = RwSignal::new(None::<(u32, u32)>);
    let connected = RwSignal::new(false);
    let no_browser = RwSignal::new(false);
    let input_error = RwSignal::new(None::<String>);
    let overlay_ref: NodeRef<leptos::html::Div> = NodeRef::new();

    // ── screencast SSE: open → stream frames → on drop, backoff & reopen ──
    //
    // `active` is shared between the reconnect loop and on_cleanup; flipping it
    // false on unmount makes the loop exit within one poll tick and drop the
    // open EventSource + its listener closures.
    let active = Arc::new(AtomicBool::new(true));
    on_cleanup({
        let active = Arc::clone(&active);
        move || active.store(false, Ordering::SeqCst)
    });

    spawn_local({
        let active = Arc::clone(&active);

        async move {
            let mut backoff = BACKOFF_START_MS;
            while active.load(Ordering::SeqCst) {
                let base = url.get_untracked();
                let endpoint = format!("{}{}", base.trim_end_matches('/'), SCREENCAST_PATH);
                let es = match EventSource::new(&endpoint) {
                    Ok(es) => es,
                    Err(_) => {
                        // Construction itself failed (rare — bad URL). Back off
                        // and try again rather than spinning.
                        TimeoutFuture::new(backoff).await;
                        backoff = (backoff * 2).min(BACKOFF_CAP_MS);
                        continue;
                    }
                };
                connected.set(true);
                no_browser.set(false);

                let errored = Rc::new(Cell::new(false));

                let on_frame = Closure::wrap(Box::new({
                    move |ev: MessageEvent| {
                        let Some(text) = ev.data().as_string() else {
                            return;
                        };
                        let Ok(v) = serde_json::from_str::<Value>(&text) else {
                            return;
                        };
                        let Some(b64) = v.get("b64").and_then(Value::as_str) else {
                            return;
                        };
                        let w = v.get("w").and_then(Value::as_u64).unwrap_or(0) as u32;
                        let h = v.get("h").and_then(Value::as_u64).unwrap_or(0) as u32;
                        frame_src.set(format!("data:image/jpeg;base64,{b64}"));
                        if w > 0 && h > 0 {
                            frame_size.set(Some((w, h)));
                        }
                        // Any frame means a browser is live; clear a stale
                        // no-browser state without waiting for a status event.
                        no_browser.set(false);
                    }
                }) as Box<dyn FnMut(MessageEvent)>);
                let _ =
                    es.add_event_listener_with_callback("frame", on_frame.as_ref().unchecked_ref());

                let on_status = Closure::wrap(Box::new({
                    move |ev: MessageEvent| {
                        let Some(text) = ev.data().as_string() else {
                            return;
                        };
                        let Ok(v) = serde_json::from_str::<Value>(&text) else {
                            return;
                        };
                        if v.get("state").and_then(Value::as_str) == Some("no-browser") {
                            no_browser.set(true);
                            frame_src.set(String::new());
                        }
                    }
                }) as Box<dyn FnMut(MessageEvent)>);
                let _ = es
                    .add_event_listener_with_callback("status", on_status.as_ref().unchecked_ref());

                let on_error = Closure::wrap(Box::new({
                    let errored = Rc::clone(&errored);
                    move |_ev: web_sys::Event| errored.set(true)
                }) as Box<dyn FnMut(web_sys::Event)>);
                es.set_onerror(Some(on_error.as_ref().unchecked_ref()));

                // Hold the connection until it errors or the pane unmounts.
                // Polling (vs. a channel) keeps teardown dead simple: the
                // listener closures are dropped HERE, outside any callback, so
                // we never free a wasm Closure while its trampoline is on stack.
                loop {
                    TimeoutFuture::new(120).await;
                    if !active.load(Ordering::SeqCst) || errored.get() {
                        break;
                    }
                }
                es.close();
                drop(on_frame);
                drop(on_status);
                drop(on_error);
                connected.set(false);
                if !active.load(Ordering::SeqCst) {
                    break;
                }
                TimeoutFuture::new(backoff).await;
                backoff = (backoff * 2).min(BACKOFF_CAP_MS);
            }
        }
    });

    // ── input forwarding ──────────────────────────────────────────────────
    let on_click = {
        move |ev: web_sys::MouseEvent| {
            let Some(el) = overlay_ref.get() else { return };
            // Focus so subsequent keydown lands on the overlay (the capture
            // surface), and so a screen reader announces it as interactive.
            let _ = el.focus();
            let Some(frame) = frame_size.get_untracked() else {
                return;
            };
            let r = el.get_bounding_client_rect();
            let rect = DisplayRect {
                left: r.left(),
                top: r.top(),
                width: r.width(),
                height: r.height(),
            };
            let Some((x, y)) =
                map_point_to_frame((ev.client_x() as f64, ev.client_y() as f64), rect, frame)
            else {
                return;
            };
            let base = url.get_untracked();
            let target = format!("{}{}", base.trim_end_matches('/'), INPUT_PATH);
            post_input(
                target,
                json!({ "kind": "click", "x": x, "y": y }),
                input_error,
            );
        }
    };

    let on_wheel = {
        move |ev: web_sys::WheelEvent| {
            let Some(el) = overlay_ref.get() else { return };
            let Some(frame) = frame_size.get_untracked() else {
                return;
            };
            let r = el.get_bounding_client_rect();
            let rect = DisplayRect {
                left: r.left(),
                top: r.top(),
                width: r.width(),
                height: r.height(),
            };
            let Some((x, y)) =
                map_point_to_frame((ev.client_x() as f64, ev.client_y() as f64), rect, frame)
            else {
                return;
            };
            let base = url.get_untracked();
            let target = format!("{}{}", base.trim_end_matches('/'), INPUT_PATH);
            post_input(
                target,
                json!({ "kind": "scroll", "x": x, "y": y, "delta_y": ev.delta_y() }),
                input_error,
            );
        }
    };

    let on_key = {
        let mac = web_sys::window()
            .and_then(|window| window.navigator().platform().ok())
            .is_some_and(|platform| platform.starts_with("Mac"));
        move |ev: web_sys::KeyboardEvent| {
            let key = ev.key();
            // Route first, prevent default only for what we forward or
            // consume — never for bypassed keys, so Tab still moves focus
            // (WCAG 2.1.2: no keyboard trap) and Cmd/Ctrl+C runs the host's
            // copy instead of typing `c` into the remote page.
            let modifiers = KeyModifiers {
                meta: ev.meta_key(),
                ctrl: ev.ctrl_key(),
                alt: ev.alt_key(),
                alt_graph: ev.get_modifier_state("AltGraph"),
                mac,
            };
            match key_forward_decision(&key, modifiers) {
                KeyForward::Release => {
                    // Escape releases the pane's focus; default-prevented so
                    // nothing further fires mid-release. The key itself is
                    // not forwarded.
                    ev.prevent_default();
                    if let Some(el) = overlay_ref.get() {
                        let _ = el.blur();
                    }
                }
                KeyForward::Type(ch) => {
                    ev.prevent_default();
                    let base = url.get_untracked();
                    let target = format!("{}{}", base.trim_end_matches('/'), INPUT_PATH);
                    post_input(
                        target,
                        json!({ "kind": "type", "text": ch.to_string() }),
                        input_error,
                    );
                }
                KeyForward::Named(named) => {
                    ev.prevent_default();
                    let base = url.get_untracked();
                    let target = format!("{}{}", base.trim_end_matches('/'), INPUT_PATH);
                    post_input(target, json!({ "kind": "key", "key": named }), input_error);
                }
                KeyForward::Bypass => {
                    // Not forwarded, not prevented: modifiers and host chords
                    // fall through to the browser, which is exactly right.
                }
            }
        }
    };

    let status_label = Signal::derive(move || {
        if daemon.browser_active.get() {
            "Agent browser live"
        } else if connected.get() {
            "Connected"
        } else {
            "Reconnecting…"
        }
        .to_string()
    });

    view! {
        <div class="workspace-browser">
            <div class="workspace-browser__toolbar">
                <span
                    class="workspace-browser__dot"
                    class:is-live=move || daemon.browser_active.get()
                    class:is-on=move || connected.get()
                    aria-hidden="true"
                ></span>
                <span class="workspace-browser__label">{status_label}</span>
                <Show when=move || input_error.get().is_some()>
                    <span class="workspace-browser__flash" role="alert">
                        {move || input_error.get().unwrap_or_default()}
                    </span>
                </Show>
            </div>
            <div class="workspace-browser__viewport">
                <img
                    class="workspace-browser__frame"
                    alt="agent browser"
                    src=move || {
                        let s = frame_src.get();
                        if s.is_empty() { None } else { Some(s) }
                    }
                />
                <div
                    class="workspace-browser__overlay"
                    role="application"
                    aria-label="Agent browser input"
                    tabindex="0"
                    node_ref=overlay_ref
                    on:click=on_click
                    on:wheel=on_wheel
                    on:keydown=on_key
                ></div>
                <Show when=move || frame_src.get().is_empty()>
                    <div class="workspace-browser__empty">
                        {move || {
                            if no_browser.get() {
                                "No agent browser running — the pane lights up when the agent opens one."
                            } else {
                                "Waiting for the agent's browser stream…"
                            }
                            .to_string()
                        }}
                    </div>
                </Show>
            </div>
        </div>
    }
}

/// Fire-and-forget a single input event to the daemon. Failures (network error
/// or non-2xx) flash a small "input failed" cue that self-clears after 1.5s;
/// success is silent. Each call is its own task so a slow dispatch never blocks
/// the next pointer event.
fn post_input(target: String, body: Value, err: RwSignal<Option<String>>) {
    let flash = move || {
        err.set(Some("input failed".to_string()));

        spawn_local(async move {
            TimeoutFuture::new(1_500).await;
            err.set(None);
        });
    };
    spawn_local(async move {
        let req = match Request::post(&target)
            .header("content-type", "application/json")
            .json(&body)
        {
            Ok(r) => r,
            Err(_) => {
                flash();
                return;
            }
        };
        match req.send().await {
            Ok(resp) if resp.ok() => {}
            _ => flash(),
        }
    });
}

// ─── tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: f64, top: f64, width: f64, height: f64) -> DisplayRect {
        DisplayRect {
            left,
            top,
            width,
            height,
        }
    }
    #[test]
    fn maps_center_with_uniform_scale() {
        // 100×100 display, 200×200 frame → 2× scale; center maps to center.
        assert_eq!(
            map_point_to_frame((50.0, 50.0), rect(0.0, 0.0, 100.0, 100.0), (200, 200)),
            Some((100.0, 100.0))
        );
    }

    #[test]
    fn accounts_for_rendered_offset() {
        // Same image rendered at viewport offset (10, 20); the point shifts
        // with it and still maps to the frame center.
        assert_eq!(
            map_point_to_frame((60.0, 70.0), rect(10.0, 20.0, 100.0, 100.0), (200, 200)),
            Some((100.0, 100.0))
        );
    }

    #[test]
    fn scales_axes_independently_for_non_square_aspect() {
        // 200×100 display, 800×600 frame: x scales 4×, y scales 6×.
        assert_eq!(
            map_point_to_frame((100.0, 50.0), rect(0.0, 0.0, 200.0, 100.0), (800, 600)),
            Some((400.0, 300.0))
        );
    }

    #[test]
    fn none_on_zero_rect() {
        assert_eq!(
            map_point_to_frame((10.0, 10.0), rect(0.0, 0.0, 0.0, 0.0), (200, 200)),
            None
        );
    }

    #[test]
    fn none_on_zero_frame_dimension() {
        assert_eq!(
            map_point_to_frame((10.0, 10.0), rect(0.0, 0.0, 100.0, 100.0), (0, 200)),
            None
        );
        assert_eq!(
            map_point_to_frame((10.0, 10.0), rect(0.0, 0.0, 100.0, 100.0), (200, 0)),
            None
        );
    }

    // ── keyboard routing (key_forward_decision) ────────────────────────────

    #[test]
    fn ascii_printables_type() {
        assert_eq!(
            key_forward_decision("a", KeyModifiers::default()),
            KeyForward::Type('a')
        );
        assert_eq!(
            key_forward_decision("Z", KeyModifiers::default()),
            KeyForward::Type('Z')
        );
        assert_eq!(
            key_forward_decision(" ", KeyModifiers::default()),
            KeyForward::Type(' ')
        );
        assert_eq!(
            key_forward_decision("1", KeyModifiers::default()),
            KeyForward::Type('1')
        );
    }

    #[test]
    fn multibyte_scalars_type_not_named_key() {
        // `é` is 2 UTF-8 bytes: byte-length routing sent it as a named key
        // the daemon rejects. Char count says one printable scalar.
        assert_eq!(
            key_forward_decision("é", KeyModifiers::default()),
            KeyForward::Type('é')
        );
        assert_eq!(
            key_forward_decision("ñ", KeyModifiers::default()),
            KeyForward::Type('ñ')
        );
        assert_eq!(
            key_forward_decision("日", KeyModifiers::default()),
            KeyForward::Type('日')
        );
        assert_eq!(
            key_forward_decision("😀", KeyModifiers::default()),
            KeyForward::Type('😀')
        );
    }

    #[test]
    fn bare_modifiers_bypass_so_host_shortcuts_run() {
        // A bare modifier's `key` is multi-char, but pin the routing anyway.
        for modifier in ["Shift", "Control", "Alt", "Meta"] {
            assert_eq!(
                key_forward_decision(modifier, KeyModifiers::default()),
                KeyForward::Bypass,
                "bare {modifier} must not be forwarded"
            );
        }
    }

    #[test]
    fn host_shortcuts_bypass_instead_of_typing() {
        for modifiers in [
            KeyModifiers {
                meta: true,
                ..KeyModifiers::default()
            },
            KeyModifiers {
                ctrl: true,
                ..KeyModifiers::default()
            },
            KeyModifiers {
                alt: true,
                ..KeyModifiers::default()
            },
            KeyModifiers {
                ctrl: true,
                alt: true,
                ..KeyModifiers::default()
            },
            KeyModifiers {
                ctrl: true,
                alt: true,
                mac: true,
                ..KeyModifiers::default()
            },
            KeyModifiers {
                ctrl: true,
                alt: true,
                mac: true,
                alt_graph: true,
                ..KeyModifiers::default()
            },
            KeyModifiers {
                meta: true,
                alt_graph: true,
                ..KeyModifiers::default()
            },
        ] {
            for key in ["c", "v", "a", "w", "t", "1", "@", "Tab"] {
                assert_eq!(
                    key_forward_decision(key, modifiers),
                    KeyForward::Bypass,
                    "host chord {key} with {modifiers:?}"
                );
            }
        }
    }

    #[test]
    fn alt_graph_resolved_text_types_with_or_without_ctrl_alt_flags() {
        for (ctrl, alt) in [(true, true), (false, true), (false, false)] {
            let modifiers = KeyModifiers {
                ctrl,
                alt,
                alt_graph: true,
                ..KeyModifiers::default()
            };
            for ch in ['@', '€', 'ł'] {
                assert_eq!(
                    key_forward_decision(&ch.to_string(), modifiers),
                    KeyForward::Type(ch)
                );
            }
            for key in ["AltGraph", "Dead", "Tab", "ArrowLeft"] {
                assert_eq!(key_forward_decision(key, modifiers), KeyForward::Bypass);
            }
            assert_eq!(
                key_forward_decision("Escape", modifiers),
                KeyForward::Release
            );
        }
    }

    #[test]
    fn mac_option_types_resolved_text_but_not_named_keys() {
        let modifiers = KeyModifiers {
            alt: true,
            mac: true,
            ..KeyModifiers::default()
        };
        for ch in ['@', 'å', 'œ', '∑'] {
            assert_eq!(
                key_forward_decision(&ch.to_string(), modifiers),
                KeyForward::Type(ch)
            );
        }
        for key in ["Alt", "Dead", "ArrowLeft", "Tab"] {
            assert_eq!(key_forward_decision(key, modifiers), KeyForward::Bypass);
        }
        assert_eq!(
            key_forward_decision("Escape", modifiers),
            KeyForward::Release
        );
    }

    #[test]
    fn named_keys_the_daemon_accepts_forward() {
        for key in [
            "Enter",
            "Backspace",
            "Tab",
            "ArrowUp",
            "ArrowDown",
            "ArrowLeft",
            "ArrowRight",
        ] {
            assert_eq!(
                key_forward_decision(key, KeyModifiers::default()),
                KeyForward::Named(key),
                "daemon dispatches {key}"
            );
        }
    }

    #[test]
    fn daemon_rejected_keys_bypass_instead_of_error_flashing() {
        // `browser_stream.rs` answers these with `unknown named key`; the old
        // handler forwarded them anyway, flashing "input failed" per press.
        for key in [
            "Delete",
            "Home",
            "End",
            "PageUp",
            "PageDown",
            "F1",
            "F12",
            "CapsLock",
            "ContextMenu",
        ] {
            assert_eq!(
                key_forward_decision(key, KeyModifiers::default()),
                KeyForward::Bypass,
                "daemon rejects {key}"
            );
        }
    }

    #[test]
    fn escape_releases_focus_rather_than_forwarding() {
        assert_eq!(
            key_forward_decision("Escape", KeyModifiers::default()),
            KeyForward::Release
        );
        // Even chorded, Escape stays a release — never a forwarded key.
        assert_eq!(
            key_forward_decision(
                "Escape",
                KeyModifiers {
                    meta: true,
                    ..KeyModifiers::default()
                }
            ),
            KeyForward::Release
        );
    }

    /// The overlay's `key` POST body is built from `DAEMON_NAMED_KEYS`, whose
    /// comment says it moves with the daemon's `named_key_def` table. Assert
    /// that for real: parse the `"X" => KeyDef` match arms out of the
    /// `named_key_def` fn in `browser_stream.rs` and require the two lists to
    /// be equal, so adding a daemon key without updating the overlay fails
    /// here, not in the field.
    #[test]
    fn daemon_named_keys_sync() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../../platform/ocean-os/crates/ocean-daemon/src/browser_stream.rs"
        );
        let src = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path));
        // Isolate `fn named_key_def` so `KeyDef` mentions elsewhere (the
        // struct definition, key_down/key_up) can't leak in.
        let fn_start = src.find("fn named_key_def").expect("named_key_def exists");
        let fn_end = src[fn_start..]
            .find("\n}")
            .map(|i| fn_start + i)
            .expect("named_key_def closes");
        let body = &src[fn_start..fn_end];
        let mut arms: Vec<&str> = Vec::new();
        let mut rest = body;
        while let Some(arm) = rest.find("=> KeyDef") {
            // The arm's key is the quoted string ending just before `=>`.
            let before = &rest[..arm];
            // `before` ends just before `=>`; trim its trailing space so the
            // last byte is the key's closing quote.
            let trimmed = before.trim_end();
            let close = trimmed.len() - 1;
            let open = trimmed[..close].rfind('"').expect("arm key is quoted");
            let key = &trimmed[open + 1..close];
            arms.push(key);
            rest = &rest[arm + "=> KeyDef".len()..];
        }
        let mut ours: Vec<&str> = DAEMON_NAMED_KEYS.to_vec();
        let mut theirs: Vec<&str> = arms;
        ours.sort_unstable();
        theirs.sort_unstable();
        assert_eq!(
            ours, theirs,
            "DAEMON_NAMED_KEYS must equal the daemon's named_key_def table; \
             update workspace_browser.rs when browser_stream.rs changes"
        );
    }

    /// Pin the overlay markup the a11y fix requires: `role="application"` and
    /// an accessible name on the focusable overlay, and `prevent_default` only
    /// inside forwarded branches (source guard, same style as
    /// dead_selector_removal.rs).
    #[test]
    fn overlay_has_role_and_accessible_name() {
        let src = include_str!("workspace_browser.rs");
        let overlay = src
            .find(r#"class="workspace-browser__overlay""#)
            .expect("overlay element exists");
        let until = src[overlay..].find('>').expect("overlay element closes");
        let attrs = &src[overlay..overlay + until];
        assert!(
            attrs.contains(r#"role="application""#),
            "overlay must carry role=application for keyboard passthrough semantics"
        );
        assert!(
            attrs.contains("aria-label"),
            "focusable overlay needs an accessible name"
        );
        assert!(
            attrs.contains(r#"tabindex="0""#),
            "overlay remains focusable"
        );
    }

    /// `prevent_default` lives only in the Release/Type/Named branches — never
    /// at the top of the handler, which re-created a full keyboard trap.
    #[test]
    fn prevent_default_only_for_forwarded_keys() {
        let src = include_str!("workspace_browser.rs");
        let handler = src
            .find("move |ev: web_sys::KeyboardEvent|")
            .expect("key handler exists");
        let body_end = src[handler..]
            .find("let status_label")
            .map(|i| handler + i)
            .unwrap_or(src.len());
        let body = &src[handler..body_end];
        assert_eq!(
            body.matches("prevent_default").count(),
            3,
            "one prevent_default per handled branch (Release/Type/Named)"
        );
        // The Bypass branch must be the only empty one.
        assert!(
            body.contains("KeyForward::Bypass =>"),
            "bypass branch keeps default behavior"
        );
        // And the blur release is wired to the overlay.
        assert!(
            body.contains("el.blur()"),
            "Escape releases focus via blur()"
        );
    }
}
