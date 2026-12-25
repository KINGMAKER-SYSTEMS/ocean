//! Ocean Surface — Leptos entry.
//!
//! Mounts the App component to <body>. Both the browser PWA build (via
//! Trunk) and the future Tauri shell load this same binary; what changes
//! between them is just the host (browser vs WKWebView).
//!
//! Float mode: add `?float=1` (or `#float`) to the URL to activate the
//! lightweight floating chat corridor instead of the full cockpit.

use leptos::prelude::*;

mod accounts;
mod agent_events_reset;
mod alerts;
mod app;
mod approvals;
mod call;
mod canvas;
mod chat_model;
mod coding_plans;
mod components;
mod computers;
mod council;
mod daemon;
mod deck;
mod device;
/// The daemon's own words for an extension's state, so every screen says the same.
#[path = "../../../../../platform/ocean-os/crates/ocean-core/src/extensions.rs"]
mod extensions;
mod extensions_panel;
mod helpers;
mod host;
mod icons;
mod island;
mod island_dynamic;
mod jobs;
mod live_output;
mod livekit;
mod markdown;
mod markdown_stream;
mod model;
mod model_control;
mod observatory;
mod older;
mod palette;
/// The daemon's own list of what a call would do, so every screen shows the same.
#[path = "../../../../../platform/ocean-os/crates/ocean-core/src/permission.rs"]
mod permission;
mod place_call;
mod rewind;
mod room_attention;
mod room_close;
mod room_markdown;
mod room_messages;
mod room_overflow;
mod room_work_card;
mod rooms;
mod rooms_workspace;
mod search;
mod sessions;
mod slash_menu;
/// The daemon's own clean-up for speech, so both cut a reply the same way.
#[path = "../../../../../platform/ocean-os/crates/ocean-core/src/speech.rs"]
mod speech;
mod team_connection;
mod transcript;
mod tts;
mod turn_waiting;
mod upkeep;
mod voice;
mod wait_notice;
mod waiting;
/// How the daemon marks a turn that nobody sent, so every screen shows it as one.
#[path = "../../../../../platform/ocean-os/crates/ocean-core/src/wake.rs"]
mod wake;
mod widget;
mod workspace;
mod workspace_browser;

use app::App;
use daemon::{Daemon, NativeBootstrap};
use widget::{float_mode_active, FloatingApp};

fn main() {
    console_error_panic_hook::set_once();
    _ = console_log::init_with_level(log::Level::Info);
    // Boot provenance: which commit is this bundle? (`OCEAN_SURFACE_REV` is
    // embedded by build.rs; also forces per-commit dist hashes — see build.rs.)
    log::info!("ocean-surface {}", env!("OCEAN_SURFACE_REV"));
    if host::running_in_tauri() {
        wasm_bindgen_futures::spawn_local(async {
            match NativeBootstrap::resolve().await {
                Some(bootstrap) => mount_surface(Some(bootstrap)),
                None => mount_to_body(|| {
                    view! { <p role="alert">"Could not load the daemon endpoint from Ocean Desktop."</p> }
                }),
            }
        });
    } else {
        mount_surface(None);
    }
}

fn mount_surface(native: Option<NativeBootstrap>) {
    mount_to_body(move || {
        let daemon = Daemon::new(native);
        if float_mode_active() {
            view! { <FloatingApp daemon=daemon /> }.into_any()
        } else {
            view! { <App daemon=daemon /> }.into_any()
        }
    });
}
