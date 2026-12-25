//! Realtime voice chat (voice phases 2/3).
//!
//! Speech-to-speech over OpenAI's Realtime API: the daemon mints an ephemeral
//! client secret (`POST /v1/voice/realtime/client-secret`, same-origin via the
//! proxy — the API key never reaches this bundle), then the browser talks
//! WebRTC directly to OpenAI: mic track up, agent audio track down, and a
//! `oai-events` data channel for tool calls.
//!
//! Conversation mode posts its SDP offer to the daemon's provider-ordered
//! realtime session route and branches on the provider it names. `codex-plan`
//! applies the returned answer SDP and carries speech only — no tool handlers,
//! so `render_component`/`write_handoff` never arrive; its assistant speech is
//! relayed into the chat session by the daemon and folded into the local
//! assistant turn from there. The `openai-api` fallback keeps the direct
//! secret-mint + OpenAI SDP round-trip and the `oai-events` data channel.
//! On `openai-api`, conversation mode always exposes `render_component` +
//! `write_handoff` and, for daemon-authorized project sessions, bounded
//! read-only workspace tools; `codex-plan` honestly cannot (speech only).
//! Assistant output-audio transcript deltas are folded into a local assistant
//! turn as they arrive, so spoken replies are readable in the live transcript.
//!
//! Planner mode is isolated from conversation tools. It exposes only bounded
//! read-only workspace inspection (`list_workspace`, `read_workspace_file`) plus
//! `propose_handoff`, whose result still waits for explicit human confirmation.
//!
//! Layout contract (consumed by app.rs): [`stage`] drives the voice-chat
//! center-stage classes; [`level`] is a 0..1 mic level the orb's water binds
//! to. Both are reference-counted process-wide signals, so conditional mounts
//! and asynchronous WebRTC callbacks cannot outlive their reactive owner.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{json, Value};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    AnalyserNode, AudioContext, HtmlAudioElement, MediaStream, MediaStreamConstraints,
    MessageEvent, RtcDataChannel, RtcIceGatheringState, RtcPeerConnection, RtcPeerConnectionState,
    RtcSdpType, RtcSessionDescriptionInit, RtcTrackEvent,
};

use super::planner::{PlannerContext, VoicePlannerBrief};
use super::vad;
use crate::daemon::Daemon;
use crate::model::{Block, Role, Turn};
use crate::tts;

/// Where the browser posts its SDP offer, authorized by the ephemeral secret.
const CALLS_URL: &str = "https://api.openai.com/v1/realtime/calls";
/// The two realtime providers the daemon's session answer can name.
const OPENAI_API_PROVIDER: &str = "openai-api";
const CODEX_PLAN_PROVIDER: &str = "codex-plan";
/// How often a live codex-plan chat re-reads the session snapshot for relayed
/// assistant speech. The daemon appends each reply as a `[voice handoff]` note;
/// the data channel carries audio only.
const CODEX_RELAY_POLL_MS: u32 = 2_000;

/// What the realtime voice session is doing right now. Drives the voice-chat
/// layout classes and the menu entry label.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum RealtimeStage {
    #[default]
    Off,
    Connecting,
    Live,
}

/// The transport is shared, but tool authority and secret minting are isolated
/// by kind. Planner never enters the conversation tool dispatcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RealtimeKind {
    Conversation,
    Planner,
}

#[derive(Clone)]
enum RealtimeConfig {
    Conversation {
        session_id: Option<String>,
        /// Canonical daemon-validated root returned with the ephemeral secret.
        /// `None` preserves the session-less/project-less two-tool contract.
        workspace_root: Option<String>,
    },
    Planner {
        context: PlannerContext,
        on_proposal: Callback<VoicePlannerBrief>,
    },
}

impl RealtimeConfig {
    fn kind(&self) -> RealtimeKind {
        match self {
            Self::Conversation { .. } => RealtimeKind::Conversation,
            Self::Planner { .. } => RealtimeKind::Planner,
        }
    }
}

/// One entry in the voice-mode menu's realtime section. The menu reads this
/// to render the right label, show any error, and decide retry vs stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealtimeMenuEntry {
    pub label: &'static str,
    pub visible_error: Option<String>,
    pub retryable: bool,
    pub active: bool,
}

// Process-wide voice status must not inherit the reactive owner active on first
// access: conditional VoiceOrb mounts and WebRTC/rAF callbacks outlive owners.
thread_local! {
    static STAGE: RefCell<Option<ArcRwSignal<RealtimeStage>>> = const { RefCell::new(None) };
    static LEVEL: RefCell<Option<ArcRwSignal<f32>>> = const { RefCell::new(None) };
    static KIND: RefCell<Option<ArcRwSignal<Option<RealtimeKind>>>> = const { RefCell::new(None) };
    /// The daemon handle, installed once from app.rs so the orb's menu entry
    /// can start a session without threading props through VoiceOrb.
    static DAEMON: RefCell<Option<Daemon>> = const { RefCell::new(None) };
    /// Everything the live session must keep alive (tracks, closures, nodes).
    static SESSION: RefCell<Option<RealtimeSession>> = const { RefCell::new(None) };
    /// The last realtime connect failure message. Cleared on fresh start
    /// and clean stop; preserved on failure so the menu reopens to it.
    static LAST_ERROR: RefCell<Option<ArcRwSignal<Option<String>>>> = const { RefCell::new(None) };
    /// Monotonic identity for the one connect attempt allowed to publish.
    static CONNECT_GENERATION: ConnectGeneration = const { ConnectGeneration(Cell::new(0)) };
    /// Mic acquired by an in-flight connect, exposed solely so `stop` can
    /// disable its tracks immediately while network work is still pending.
    static CONNECTING_MIC: RefCell<Option<(u64, MediaStream)>> = const { RefCell::new(None) };
    /// The provider named by the daemon's realtime session answer for the live
    /// chat (`openai-api` or `codex-plan`). Drives the existing voice status
    /// line only; cleared with the session.
    static LIVE_PROVIDER: RefCell<Option<ArcRwSignal<Option<String>>>> = const { RefCell::new(None) };
    /// This chat already used its one automatic reconnect. Reset by a user start.
    static RECONNECTED: Cell<bool> = const { Cell::new(false) };
}

const DISCONNECTED: &str = "Voice chat disconnected.";

/// The voice-chat stage signal (created on first access).
pub fn stage() -> ArcRwSignal<RealtimeStage> {
    STAGE.with(|cell| {
        cell.borrow_mut()
            .get_or_insert_with(|| ArcRwSignal::new(RealtimeStage::Off))
            .clone()
    })
}

/// Live mic level 0..1 for the orb's audio-reactive water.
pub fn level() -> ArcRwSignal<f32> {
    LEVEL.with(|cell| {
        cell.borrow_mut()
            .get_or_insert_with(|| ArcRwSignal::new(0.0))
            .clone()
    })
}

pub fn active_kind() -> ArcRwSignal<Option<RealtimeKind>> {
    KIND.with(|cell| {
        cell.borrow_mut()
            .get_or_insert_with(|| ArcRwSignal::new(None))
            .clone()
    })
}

/// The live voice chat's provider (`openai-api` or `codex-plan`), once the
/// daemon's realtime session answer names one. `None` while off or connecting.
pub fn live_provider() -> ArcRwSignal<Option<String>> {
    LIVE_PROVIDER.with(|cell| {
        cell.borrow_mut()
            .get_or_insert_with(|| ArcRwSignal::new(None))
            .clone()
    })
}

/// The last realtime connect failure, if any. Lazily created.
pub fn last_error() -> ArcRwSignal<Option<String>> {
    LAST_ERROR.with(|cell| {
        cell.borrow_mut()
            .get_or_insert_with(|| ArcRwSignal::new(None))
            .clone()
    })
}

/// The voice-menu entry label and error state for the realtime row.
/// Off with an error → "Retry voice chat" with the error visible.
/// Live → "End voice chat", error cleared.
pub fn voice_menu_realtime_entry(
    stage: RealtimeStage,
    last_error: Option<&str>,
) -> RealtimeMenuEntry {
    match stage {
        RealtimeStage::Off => {
            if let Some(err) = last_error {
                RealtimeMenuEntry {
                    label: "Retry voice chat",
                    visible_error: Some(err.to_string()),
                    retryable: true,
                    active: false,
                }
            } else {
                RealtimeMenuEntry {
                    label: "Voice chat",
                    visible_error: None,
                    retryable: false,
                    active: false,
                }
            }
        }
        RealtimeStage::Connecting => RealtimeMenuEntry {
            label: "Connecting voice chat…",
            visible_error: None,
            retryable: false,
            active: true,
        },
        RealtimeStage::Live => RealtimeMenuEntry {
            label: "End voice chat",
            visible_error: None,
            retryable: false,
            active: true,
        },
    }
}

/// Map a raw realtime error to a user-facing message, hiding credential
/// leak details. Errors containing "no OpenAI credential configured" get
/// the exact text "Voice chat needs an OpenAI API key."; of an answer of the
/// daemon only its words are kept.
pub fn user_facing_realtime_error(raw: &str) -> String {
    if raw.contains("no OpenAI credential configured") {
        return "Voice chat needs an OpenAI API key.".to_string();
    }
    let answer = raw.find('{').map(|start| &raw[start..]);
    let answer = answer.and_then(|answer| serde_json::from_str::<Value>(answer).ok());
    let words = answer.as_ref().and_then(|answer| answer["error"].as_str());
    words.unwrap_or(raw).to_string()
}

/// Install the daemon handle once from the application shell. Process-wide
/// status signals are reference-counted and therefore safe to create lazily.
pub fn install(daemon: Daemon) {
    DAEMON.with(|d| *d.borrow_mut() = Some(daemon));
}

fn daemon() -> Option<Daemon> {
    DAEMON.with(|d| d.borrow().clone())
}

/// Shared, optional handle to the self-rescheduling level-meter frame closure.
type FrameCell = Rc<RefCell<Option<Closure<dyn FnMut()>>>>;

/// Latest animation frame owned by the level meter. Each frame replaces the
/// completed handle with its successor so teardown cancels the frame that is
/// actually still queued before dropping the callback closure.
#[derive(Clone)]
struct LevelMeterRafHandle(Rc<Cell<Option<i32>>>);

impl LevelMeterRafHandle {
    fn empty() -> Self {
        Self(Rc::new(Cell::new(None)))
    }

    #[cfg(test)]
    fn new(handle: i32) -> Self {
        let slot = Self::empty();
        slot.replace_after_frame(handle);
        slot
    }

    fn replace_after_frame(&self, handle: i32) {
        self.0.set(Some(handle));
    }

    fn take_for_teardown(&self) -> Option<i32> {
        self.0.take()
    }
}

/// One cancellation identity for asynchronous connect attempts. Starting or
/// stopping advances the generation; only the latest attempt may publish.
#[derive(Default)]
struct ConnectGeneration(Cell<u64>);

impl ConnectGeneration {
    fn begin(&self) -> u64 {
        let next = self.0.get().wrapping_add(1);
        self.0.set(next);
        next
    }

    fn cancel(&self) {
        let _ = self.begin();
    }

    fn is_current(&self, attempt: u64) -> bool {
        self.0.get() == attempt
    }

    fn publish_if_current(&self, attempt: u64, publish: impl FnOnce()) -> bool {
        if !self.is_current(attempt) {
            return false;
        }
        publish();
        true
    }
}

fn begin_connect_attempt() -> u64 {
    CONNECT_GENERATION.with(ConnectGeneration::begin)
}

fn cancel_connect_attempt() {
    CONNECT_GENERATION.with(ConnectGeneration::cancel);
}

fn connect_attempt_is_current(attempt: u64) -> bool {
    CONNECT_GENERATION.with(|generation| generation.is_current(attempt))
}

fn ensure_connect_attempt_current(attempt: u64) -> Result<(), String> {
    connect_attempt_is_current(attempt)
        .then_some(())
        .ok_or_else(|| "voice chat cancelled".to_string())
}

fn stop_media_stream(mic: &MediaStream) {
    for track in mic.get_tracks().iter() {
        if let Ok(track) = track.dyn_into::<web_sys::MediaStreamTrack>() {
            track.stop();
        }
    }
}

fn register_connecting_mic(attempt: u64, mic: &MediaStream) -> Result<(), String> {
    ensure_connect_attempt_current(attempt)?;
    CONNECTING_MIC.with(|slot| {
        if let Some((_, previous)) = slot.borrow_mut().replace((attempt, mic.clone())) {
            stop_media_stream(&previous);
        }
    });
    Ok(())
}

fn clear_connecting_mic(attempt: u64, stop: bool) {
    let mic = CONNECTING_MIC.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.as_ref().is_some_and(|(id, _)| *id == attempt) {
            slot.take().map(|(_, mic)| mic)
        } else {
            None
        }
    });
    if stop {
        if let Some(mic) = mic {
            stop_media_stream(&mic);
        }
    }
}

fn cancel_connecting_mic() {
    if let Some((_, mic)) = CONNECTING_MIC.with(|slot| slot.borrow_mut().take()) {
        stop_media_stream(&mic);
    }
}

struct MicGuard(Option<MediaStream>);

impl MicGuard {
    fn new(mic: MediaStream) -> Self {
        Self(Some(mic))
    }

    fn stream(&self) -> &MediaStream {
        self.0.as_ref().expect("mic guard must be armed")
    }

    fn into_inner(mut self) -> MediaStream {
        self.0.take().expect("mic guard must be armed")
    }
}

impl Drop for MicGuard {
    fn drop(&mut self) {
        if let Some(mic) = &self.0 {
            stop_media_stream(mic);
        }
    }
}

fn teardown_transport(
    pc: &RtcPeerConnection,
    channel: &RtcDataChannel,
    audio_el: &HtmlAudioElement,
) {
    channel.set_onopen(None);
    channel.set_onmessage(None);
    channel.set_onclose(None);
    pc.set_ontrack(None);
    pc.set_onconnectionstatechange(None);
    channel.close();
    pc.close();
    audio_el.set_src_object(None);
}

struct PendingTransport(Option<(RtcPeerConnection, RtcDataChannel, HtmlAudioElement)>);

impl PendingTransport {
    fn new(pc: &RtcPeerConnection, channel: &RtcDataChannel, audio_el: &HtmlAudioElement) -> Self {
        Self(Some((pc.clone(), channel.clone(), audio_el.clone())))
    }

    fn disarm(&mut self) {
        self.0.take();
    }
}

impl Drop for PendingTransport {
    fn drop(&mut self) {
        if let Some((pc, channel, audio_el)) = &self.0 {
            teardown_transport(pc, channel, audio_el);
        }
    }
}

/// Live session state. Dropping this (via [`stop`]) releases the mic, closes
/// the peer connection, and silences the remote audio element.
struct RealtimeSession {
    pc: RtcPeerConnection,
    channel: RtcDataChannel,
    mic: MediaStream,
    audio_el: HtmlAudioElement,
    ctx: Option<AudioContext>,
    raf_handle: LevelMeterRafHandle,
    frame_cell: Option<FrameCell>,
    running: Rc<RefCell<bool>>,
    /// Event/track/message closures that must outlive their registration.
    _closures: Vec<Box<dyn std::any::Any>>,
}

impl Drop for RealtimeSession {
    fn drop(&mut self) {
        *self.running.borrow_mut() = false;
        if let (Some(handle), Some(win)) = (self.raf_handle.take_for_teardown(), web_sys::window())
        {
            let _ = win.cancel_animation_frame(handle);
        }
        if let Some(cell) = self.frame_cell.take() {
            cell.borrow_mut().take();
        }
        if let Some(ctx) = self.ctx.take() {
            let _ = ctx.close();
        }
        teardown_transport(&self.pc, &self.channel, &self.audio_el);
        stop_media_stream(&self.mic);
    }
}

/// Start a realtime voice chat. No-op while one is already connecting/live.
/// Failures reset the stage to `Off` and surface through the shared voice
/// status line. The active chat session (when any) scopes the daemon
/// briefing and the handoff target.
pub fn start() {
    let Some(daemon) = daemon() else {
        super::report_status("voice chat unavailable — daemon handle not installed".into());
        return;
    };
    let session_id = daemon.session_id.get_untracked();
    RECONNECTED.with(|used| used.set(false));
    start_with_config(
        daemon,
        RealtimeConfig::Conversation {
            session_id,
            workspace_root: None,
        },
    );
}

/// Start the isolated propose-only planner transport. A valid proposal is
/// published locally through `on_proposal`; no daemon mutation is reachable.
pub fn start_planner(context: PlannerContext, on_proposal: Callback<VoicePlannerBrief>) {
    let Some(daemon) = daemon() else {
        super::report_status("voice planner unavailable — daemon handle not installed".into());
        return;
    };
    RECONNECTED.with(|used| used.set(false));
    start_with_config(
        daemon,
        RealtimeConfig::Planner {
            context,
            on_proposal,
        },
    );
}

fn start_with_config(daemon: Daemon, config: RealtimeConfig) {
    if stage().get_untracked() != RealtimeStage::Off {
        return;
    }
    if tts::is_playing() {
        tts::stop();
    }
    cancel_connecting_mic();
    let attempt = begin_connect_attempt();
    last_error().set(None);
    live_provider().set(None);
    active_kind().set(Some(config.kind()));
    stage().set(RealtimeStage::Connecting);
    spawn_local(async move {
        match connect(daemon, config, attempt).await {
            Ok(session) => {
                let mut pending = Some(session);
                let published = CONNECT_GENERATION.with(|generation| {
                    generation.publish_if_current(attempt, || {
                        clear_connecting_mic(attempt, false);
                        let session = pending.take().expect("pending realtime session");
                        SESSION.with(|slot| {
                            if let Some(previous) = slot.borrow_mut().replace(session) {
                                drop(previous);
                            }
                        });
                    })
                });
                if !published {
                    clear_connecting_mic(attempt, true);
                    drop(pending);
                }
            }
            Err(msg) => {
                clear_connecting_mic(attempt, true);
                CONNECT_GENERATION.with(|generation| {
                    generation.publish_if_current(attempt, || {
                        stage().set(RealtimeStage::Off);
                        active_kind().set(None);
                        live_provider().set(None);
                        level().set(0.0);
                        let humanized = user_facing_realtime_error(&msg);
                        super::report_status(format!("voice chat failed: {humanized}"));
                        last_error().set(Some(humanized));
                        // The user wasn't at the menu for an automatic reconnect.
                        if RECONNECTED.with(Cell::get) {
                            super::say_failure(DISCONNECTED);
                        }
                    });
                });
            }
        }
    });
}

/// A dropped chat reconnects by itself once. A planner chat doesn't: the plan
/// being talked through lives only in the lost connection.
fn may_reconnect(kind: RealtimeKind, already_reconnected: bool) -> bool {
    kind == RealtimeKind::Conversation && !already_reconnected
}

/// The connection dropped without the user ending the chat. Reconnect once; after
/// that, say so and leave "Retry voice chat" in the menu.
fn end_dropped_chat(daemon: Daemon, config: RealtimeConfig) {
    let already_reconnected = RECONNECTED.with(|used| used.replace(true));
    stop();
    if may_reconnect(config.kind(), already_reconnected) {
        super::report_status("voice chat dropped — reconnecting…".into());
        start_with_config(daemon, config);
    } else {
        last_error().set(Some(DISCONNECTED.into()));
        super::report_status(DISCONNECTED.into());
        super::say_failure(DISCONNECTED);
    }
}

/// End the voice chat: release the mic, close the channel + peer connection,
/// drop the remote audio, stop the level meter, stage → Off.
pub fn stop() {
    cancel_connect_attempt();
    cancel_connecting_mic();
    drop(SESSION.with(|slot| slot.borrow_mut().take()));
    stage().set(RealtimeStage::Off);
    active_kind().set(None);
    live_provider().set(None);
    level().set(0.0);
    last_error().set(None);
}

/// Full connect flow: provider-branched session → mic → peer connection → SDP
/// round-trip. The offer goes to the daemon's provider-ordered realtime session
/// route: `codex-plan` answers with its own SDP and relays assistant speech
/// into the chat session; the `openai-api` fallback keeps the direct
/// secret-mint + OpenAI SDP round-trip unchanged.
async fn connect(
    daemon: Daemon,
    config: RealtimeConfig,
    attempt: u64,
) -> Result<RealtimeSession, String> {
    // 1. Ephemeral secret from the daemon (same-origin through the proxy).
    // Planner keeps the secret-only flow: codex-plan cannot serve the planner
    // purpose yet, and a planner voice chat never enters the session route.
    let secret = match &config {
        RealtimeConfig::Conversation { session_id, .. } => {
            daemon.realtime_client_secret(session_id.clone()).await?
        }
        RealtimeConfig::Planner { context, .. } => {
            daemon.realtime_planner_client_secret(context).await?
        }
    };
    ensure_connect_attempt_current(attempt)?;
    // Bind conversation tool fulfillment to the canonical root returned by the
    // daemon for this exact session mint. The browser never nominates a root.
    let config = match config {
        RealtimeConfig::Conversation { session_id, .. } => RealtimeConfig::Conversation {
            session_id,
            workspace_root: secret.workspace_root.clone(),
        },
        planner @ RealtimeConfig::Planner { .. } => planner,
    };

    // 2. Mic with echo cancellation — same constraints as the listen loop, so
    //    the agent's own voice doesn't feed back into the conversation.
    let window = web_sys::window().ok_or("no window")?;
    let media = window
        .navigator()
        .media_devices()
        .map_err(|_| "this browser cannot record audio".to_string())?;
    let constraints = MediaStreamConstraints::new();
    let audio_opts = js_sys::Object::new();
    let set = |k: &str, v: bool| {
        let _ = js_sys::Reflect::set(&audio_opts, &JsValue::from_str(k), &JsValue::from_bool(v));
    };
    set("echoCancellation", true);
    set("noiseSuppression", true);
    set("autoGainControl", true);
    constraints.set_audio(&audio_opts);
    let mic: MediaStream = JsFuture::from(
        media
            .get_user_media_with_constraints(&constraints)
            .map_err(|_| "microphone unavailable".to_string())?,
    )
    .await
    .map_err(|_| "microphone permission denied".to_string())?
    .dyn_into()
    .map_err(|_| "no media stream".to_string())?;
    let mic = MicGuard::new(mic);
    ensure_connect_attempt_current(attempt)?;
    register_connecting_mic(attempt, mic.stream())?;

    // 3. Peer connection: mic track up, remote audio into a detached <audio>.
    // Create fallible DOM resources before the peer so every later failure is
    // covered by PendingTransport.
    let document = window.document().ok_or("no document")?;
    let audio_el: HtmlAudioElement = document
        .create_element("audio")
        .map_err(|_| "cannot create audio element".to_string())?
        .unchecked_into();
    audio_el.set_autoplay(true);
    let pc = RtcPeerConnection::new().map_err(|_| "cannot create peer connection".to_string())?;
    for track in mic.stream().get_tracks().iter() {
        if let Ok(track) = track.dyn_into::<web_sys::MediaStreamTrack>() {
            let _ = pc.add_track(&track, mic.stream(), &js_sys::Array::new());
        }
    }

    let mut closures: Vec<Box<dyn std::any::Any>> = Vec::new();
    let audio_for_track = audio_el.clone();
    let ontrack = Closure::wrap(Box::new(move |ev: RtcTrackEvent| {
        let streams = ev.streams();
        if streams.length() > 0 {
            let stream: MediaStream = streams.get(0).unchecked_into();
            audio_for_track.set_src_object(Some(&stream));
            let _ = audio_for_track.play();
        }
    }) as Box<dyn FnMut(RtcTrackEvent)>);
    pc.set_ontrack(Some(ontrack.as_ref().unchecked_ref()));
    closures.push(Box::new(ontrack));

    // 4. Data channel for Realtime events (tool calls ride here).
    let channel = pc.create_data_channel("oai-events");
    let mut transport = PendingTransport::new(&pc, &channel, &audio_el);
    let onopen = Closure::wrap(Box::new(move || {
        if connect_attempt_is_current(attempt) {
            stage().set(RealtimeStage::Live);
        }
    }) as Box<dyn FnMut()>);
    channel.set_onopen(Some(onopen.as_ref().unchecked_ref()));
    closures.push(Box::new(onopen));

    let daemon_for_events = daemon.clone();
    let config_for_events = config.clone();
    let onmessage = Closure::wrap(Box::new(move |ev: MessageEvent| {
        if connect_attempt_is_current(attempt) {
            if let Some(text) = ev.data().as_string() {
                handle_server_event(&daemon_for_events, &config_for_events, &text);
            }
        }
    }) as Box<dyn FnMut(MessageEvent)>);
    channel.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));
    closures.push(Box::new(onmessage));

    // Defer teardown one event-loop turn: the session owns these Closures, so
    // dropping one from inside itself is invalid wasm-bindgen lifecycle.
    let on_dropped = {
        let (daemon, config) = (daemon.clone(), config.clone());
        Rc::new(move || {
            let (daemon, config) = (daemon.clone(), config.clone());
            spawn_local(async move {
                gloo_timers::future::TimeoutFuture::new(0).await;
                if connect_attempt_is_current(attempt) {
                    end_dropped_chat(daemon, config);
                }
            });
        })
    };
    let on_channel_dropped = on_dropped.clone();
    let onclose = Closure::wrap(Box::new(move || {
        if connect_attempt_is_current(attempt) && stage().get_untracked() == RealtimeStage::Live {
            on_channel_dropped();
        }
    }) as Box<dyn FnMut()>);
    channel.set_onclose(Some(onclose.as_ref().unchecked_ref()));
    closures.push(Box::new(onclose));

    // A lost network may never close the channel. "Failed" is final for the peer
    // connection, live or still connecting.
    let pc_for_state = pc.clone();
    let onstate = Closure::wrap(Box::new(move || {
        if pc_for_state.connection_state() == RtcPeerConnectionState::Failed {
            on_dropped();
        }
    }) as Box<dyn FnMut()>);
    pc.set_onconnectionstatechange(Some(onstate.as_ref().unchecked_ref()));
    closures.push(Box::new(onstate));

    // 5. SDP offer → OpenAI, answer back. Wait briefly for ICE gathering so
    //    the offer carries candidates (the calls endpoint is non-trickle).
    let offer = JsFuture::from(pc.create_offer())
        .await
        .map_err(|_| "createOffer failed".to_string())?;
    ensure_connect_attempt_current(attempt)?;
    let offer_init: RtcSessionDescriptionInit = offer.unchecked_into();
    JsFuture::from(pc.set_local_description(&offer_init))
        .await
        .map_err(|_| "setLocalDescription failed".to_string())?;
    ensure_connect_attempt_current(attempt)?;
    for _ in 0..20 {
        ensure_connect_attempt_current(attempt)?;
        if pc.ice_gathering_state() == RtcIceGatheringState::Complete {
            break;
        }
        sleep_ms(100).await;
    }
    let sdp = pc
        .local_description()
        .ok_or("no local description".to_string())?
        .sdp();

    // Planner, and a conversation whose daemon answered with the openai-api
    // secret shape, keep the direct SDP round-trip with OpenAI. A conversation
    // first posts its offer to the daemon's provider-ordered session route:
    // codex-plan answers with its own SDP; the fallback is the same secret
    // flow, so nothing about today's openai-api path changes.
    let mut codex_answer: Option<(String, &'static str)> = None;
    if let RealtimeConfig::Conversation { session_id, .. } = &config {
        match daemon.realtime_session(session_id.clone(), &sdp).await {
            Ok(answer) => match answer.split() {
                (CODEX_PLAN_PROVIDER, Some(answer_sdp)) => {
                    codex_answer = Some((answer_sdp, CODEX_PLAN_PROVIDER));
                }
                (OPENAI_API_PROVIDER, _) => {}
                (provider, _) => {
                    // A provider this surface does not model: do not guess a
                    // transport. Fail closed into the retryable voice error.
                    return Err(format!("unsupported realtime provider: {provider}"));
                }
            },
            // Older daemons have no session route. The secret mint already
            // succeeded, so the direct OpenAI round-trip remains available.
            Err(error) if error.starts_with("session offer failed") => {}
            Err(error) => return Err(error),
        }
        ensure_connect_attempt_current(attempt)?;
    }
    let answer_provider = codex_answer
        .as_ref()
        .map(|(_, provider)| *provider)
        .unwrap_or(OPENAI_API_PROVIDER);
    let answer_sdp = match codex_answer.take() {
        Some((answer_sdp, _)) => answer_sdp,
        None => {
            let call_url = format!("{CALLS_URL}?model={}", urlencode(&secret.model));
            let resp = gloo_net::http::Request::post(&call_url)
                .header("authorization", &format!("Bearer {}", secret.client_secret))
                .header("content-type", "application/sdp")
                .body(sdp)
                .map_err(|e| format!("offer encode failed: {e}"))?
                .send()
                .await
                .map_err(|e| format!("offer POST failed: {e}"))?;
            ensure_connect_attempt_current(attempt)?;
            if !resp.ok() {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                ensure_connect_attempt_current(attempt)?;
                return Err(format!("realtime call rejected ({status}): {text}"));
            }
            let answer_sdp = resp
                .text()
                .await
                .map_err(|e| format!("answer unreadable: {e}"))?;
            ensure_connect_attempt_current(attempt)?;
            answer_sdp
        }
    };
    live_provider().set(Some(answer_provider.to_string()));
    let answer_init = RtcSessionDescriptionInit::new(RtcSdpType::Answer);
    answer_init.set_sdp(&answer_sdp);
    JsFuture::from(pc.set_remote_description(&answer_init))
        .await
        .map_err(|_| "setRemoteDescription failed".to_string())?;
    ensure_connect_attempt_current(attempt)?;

    // 6. codex-plan: the assistant turn arrives through the daemon's transcript
    //    relay, not the data channel. Fold each relayed note into the live
    //    projection exactly as the data-channel events do, until this attempt
    //    stops being live. openai-api keeps the data-channel event path.
    let codex_plan_live = live_provider().get_untracked().as_deref() == Some(CODEX_PLAN_PROVIDER);
    if codex_plan_live {
        if let RealtimeConfig::Conversation { session_id, .. } = &config {
            let daemon = daemon.clone();
            let session_id = session_id.clone();
            // Publish Live from here rather than the data channel's onopen: a
            // codex-plan thread carries audio only, so "oai-events" may never
            // open and the chat must not sit at Connecting forever.
            if connect_attempt_is_current(attempt) {
                stage().set(RealtimeStage::Live);
            }
            if session_id.is_some() {
                spawn_local(async move {
                    loop {
                        gloo_timers::future::TimeoutFuture::new(CODEX_RELAY_POLL_MS).await;
                        if connect_attempt_is_current(attempt)
                            && stage().get_untracked() == RealtimeStage::Live
                        {
                            refresh_codex_plan_transcript(&daemon, session_id.as_deref()).await;
                        } else {
                            break;
                        }
                    }
                });
            }
        }
    }

    // 7. Mic level meter for the orb's water (same analyser+rAF pattern as
    //    the hands-free listen loop; ~60Hz, torn down by RealtimeSession::drop).
    let (ctx, raf_handle, frame_cell, running) = start_level_meter(mic.stream())?;
    let mic = mic.into_inner();
    transport.disarm();

    Ok(RealtimeSession {
        pc,
        channel,
        mic,
        audio_el,
        ctx: Some(ctx),
        raf_handle,
        frame_cell: Some(frame_cell),
        running,
        _closures: closures,
    })
}

/// Teardown bundle [`start_level_meter`] hands back: audio context, rAF id,
/// the frame cell, and the running flag `stop` flips.
type LevelMeterHandles = (
    AudioContext,
    LevelMeterRafHandle,
    FrameCell,
    Rc<RefCell<bool>>,
);

/// Analyser + self-rescheduling rAF loop writing [`level`]. Returns the
/// handles [`stop`] needs for teardown.
fn start_level_meter(mic: &MediaStream) -> Result<LevelMeterHandles, String> {
    let window = web_sys::window().ok_or("no window")?;
    let ctx = AudioContext::new().map_err(|_| "no audio context".to_string())?;
    let source = ctx
        .create_media_stream_source(mic)
        .map_err(|_| "cannot tap mic".to_string())?;
    let analyser: AnalyserNode = ctx
        .create_analyser()
        .map_err(|_| "cannot create analyser".to_string())?;
    analyser.set_fft_size(1024);
    source
        .connect_with_audio_node(&analyser)
        .map_err(|_| "cannot connect analyser".to_string())?;

    let running = Rc::new(RefCell::new(true));
    let running2 = running.clone();
    let buf_len = analyser.fft_size() as usize;
    let frame_cell: FrameCell = Rc::new(RefCell::new(None));
    let frame_cell2 = frame_cell.clone();
    let window2 = window.clone();
    let raf_handle = LevelMeterRafHandle::empty();
    let raf_handle2 = raf_handle.clone();

    let on_frame = Closure::wrap(Box::new(move || {
        if !*running2.borrow() {
            return;
        }
        let mut samples = vec![0.0f32; buf_len];
        analyser.get_float_time_domain_data(&mut samples);
        // RMS of speech peaks around ~0.25 with AGC; scale into 0..1.
        let v = (vad::rms(&samples) * 4.0).clamp(0.0, 1.0);
        level().set(v);
        if let Some(cb) = frame_cell2.borrow().as_ref() {
            if let Ok(handle) = window2.request_animation_frame(cb.as_ref().unchecked_ref()) {
                raf_handle2.replace_after_frame(handle);
            }
        }
    }) as Box<dyn FnMut()>);
    let handle = window
        .request_animation_frame(on_frame.as_ref().unchecked_ref())
        .map_err(|_| "cannot schedule level meter".to_string())?;
    raf_handle.replace_after_frame(handle);
    *frame_cell.borrow_mut() = Some(on_frame);
    Ok((ctx, raf_handle, frame_cell, running))
}

const REALTIME_REPLY_TURN_PREFIX: &str = "voice-realtime:";

fn realtime_reply_id(event: &Value) -> Option<String> {
    event
        .pointer("/item_id")
        .or_else(|| event.pointer("/response_id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

/// Fold a streaming realtime reply into one stable local assistant turn. The
/// final event replaces accumulated deltas with the authoritative transcript,
/// repairing a dropped/duplicated data-channel delta without creating a second
/// bubble. This is a live Surface projection; daemon session history remains the
/// authority on a later reload.
pub(crate) fn apply_realtime_reply_text(
    turns: &mut Vec<Turn>,
    reply_id: &str,
    text: &str,
    replace: bool,
) {
    if reply_id.is_empty() || text.is_empty() {
        return;
    }
    let turn_id = format!("{REALTIME_REPLY_TURN_PREFIX}{reply_id}");
    let turn = match turns
        .iter_mut()
        .find(|turn| turn.turn_id.as_deref() == Some(turn_id.as_str()))
    {
        Some(turn) => turn,
        None => {
            turns.push(Turn {
                turn_id: Some(turn_id),
                role: Role::Assistant,
                blocks: vec![Block::Text(String::new())],
            });
            turns.last_mut().expect("realtime turn was just pushed")
        }
    };
    let block = match turn
        .blocks
        .iter_mut()
        .find(|block| matches!(block, Block::Text(_)))
    {
        Some(block) => block,
        None => {
            turn.blocks.push(Block::Text(String::new()));
            turn.blocks.last_mut().expect("text block was just pushed")
        }
    };
    let Block::Text(current) = block else {
        unreachable!("selected or inserted a text block")
    };
    if replace {
        *current = text.to_string();
    } else {
        current.push_str(text);
    }
}

/// One server event off the data channel. Audio transcript deltas stream into
/// the live chat projection; tool calls are dispatched from the completed
/// response (`response.done` carries every `function_call` output item with its
/// full `arguments` string — no delta assembly needed).
fn handle_server_event(daemon: &Daemon, config: &RealtimeConfig, text: &str) {
    let Ok(event) = serde_json::from_str::<Value>(text) else {
        return;
    };
    match event.pointer("/type").and_then(Value::as_str) {
        Some("response.output_audio_transcript.delta") | Some("response.output_text.delta")
            if matches!(config, RealtimeConfig::Conversation { .. }) =>
        {
            if let (Some(reply_id), Some(delta)) = (
                realtime_reply_id(&event),
                event.pointer("/delta").and_then(Value::as_str),
            ) {
                daemon
                    .turns
                    .update(|turns| apply_realtime_reply_text(turns, &reply_id, delta, false));
            }
        }
        Some("response.output_audio_transcript.done") | Some("response.output_text.done")
            if matches!(config, RealtimeConfig::Conversation { .. }) =>
        {
            let complete = event
                .pointer("/transcript")
                .or_else(|| event.pointer("/text"))
                .and_then(Value::as_str);
            if let (Some(reply_id), Some(complete)) = (realtime_reply_id(&event), complete) {
                daemon
                    .turns
                    .update(|turns| apply_realtime_reply_text(turns, &reply_id, complete, true));
            }
        }
        Some("response.done") => {
            let items = event
                .pointer("/response/output")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for item in &items {
                if item.pointer("/type").and_then(Value::as_str) != Some("function_call") {
                    continue;
                }
                let name = item.pointer("/name").and_then(Value::as_str).unwrap_or("");
                let call_id = item
                    .pointer("/call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let raw_args = item
                    .pointer("/arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match config {
                    RealtimeConfig::Conversation {
                        session_id,
                        workspace_root,
                    } => {
                        let args = serde_json::from_str(raw_args).unwrap_or(Value::Null);
                        dispatch_tool(
                            daemon,
                            session_id.as_deref(),
                            workspace_root.as_deref(),
                            name,
                            call_id,
                            args,
                        );
                    }
                    RealtimeConfig::Planner {
                        context,
                        on_proposal,
                    } => {
                        dispatch_planner_tool(
                            daemon,
                            context,
                            name,
                            call_id,
                            raw_args,
                            *on_proposal,
                        );
                    }
                }
            }
        }
        Some("error") => {
            let msg = event
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("realtime error");
            super::report_status(format!("voice chat: {msg}"));
        }
        _ => {}
    }
}

/// A `codex-plan` realtime session carries speech only: the daemon's app-server
/// path registers no tool handlers, so `render_component`, `write_handoff` and
/// the workspace reads cannot arrive, and the assistant transcript rides the
/// daemon's relay stream instead of the data channel. Each relayed note is
/// folded into the local assistant turn exactly as the data-channel events do
/// today. Status text only — no new controls.
async fn refresh_codex_plan_transcript(daemon: &Daemon, session_id: Option<&str>) {
    let Some(session_id) = session_id else {
        return;
    };
    if crate::daemon::refresh_voice_relay_notes(daemon, session_id)
        .await
        .is_some_and(|folded| folded > 0)
    {
        super::report_status("voice chat (codex-plan): reply noted in the chat".into());
    }
}

/// Run one planner tool call and answer it on the data channel so the planner can
/// keep talking. Planner tools remain read-only except `propose_handoff`, which
/// only populates the human review card and creates no session/work.
fn dispatch_planner_tool(
    daemon: &Daemon,
    context: &PlannerContext,
    name: &str,
    call_id: String,
    raw_args: &str,
    on_proposal: Callback<VoicePlannerBrief>,
) {
    match name {
        "propose_handoff" => match validate_planner_tool_call(name, raw_args) {
            Ok(proposal) => {
                on_proposal.run(proposal);
                send_tool_output(
                    &call_id,
                    "proposal ready for human review; no session or work was created",
                );
            }
            Err(error) => send_tool_output(
                &call_id,
                &format!("proposal rejected: {error}. Revise it and call propose_handoff again"),
            ),
        },
        "list_workspace" | "read_workspace_file" => {
            let daemon = daemon.clone();
            let context = context.clone();
            let name = name.to_string();
            let args = raw_args.to_string();
            spawn_local(async move {
                let output = match name.as_str() {
                    "list_workspace" => {
                        workspace_list(&daemon, &context.workspace_root, &args).await
                    }
                    "read_workspace_file" => {
                        workspace_read_file(&daemon, &context.workspace_root, &args).await
                    }
                    _ => unreachable!("matched planner read-only tool"),
                };
                send_tool_output(&call_id, &output);
            });
        }
        _ => send_tool_output(
            &call_id,
            &format!("tool `{name}` is unavailable in planner mode"),
        ),
    }
}

fn validate_planner_tool_call(name: &str, raw_args: &str) -> Result<VoicePlannerBrief, String> {
    if name != "propose_handoff" {
        return Err(format!("tool `{name}` is unavailable in planner mode"));
    }
    VoicePlannerBrief::from_tool_arguments(raw_args)
}

async fn workspace_list(daemon: &Daemon, workspace_root: &str, raw_args: &str) -> String {
    let relative = match planner_relative_path_from_args(raw_args) {
        Ok(path) => path,
        Err(error) => return planner_error(&error),
    };
    let absolute = planner_workspace_path(workspace_root, &relative);
    match crate::daemon::fetch_fs_dirs_with_files(&daemon.url.get_untracked(), &absolute).await {
        Some(resp) if resp.error.is_none() => {
            if !planner_path_is_within_workspace(&resp.path, workspace_root) {
                return planner_error("resolved path is outside the validated workspace");
            }
            let dirs: Vec<_> = resp
                .dirs
                .iter()
                .take(40)
                .map(|entry| {
                    json!({
                        "name": entry.name,
                        "git": entry.git,
                        "is_repo": entry.is_repo,
                        "git_branch": entry.git_branch,
                    })
                })
                .collect();
            let files: Vec<_> = resp
                .files
                .iter()
                .take(80)
                .map(|entry| json!({ "name": entry.name, "size": entry.size }))
                .collect();
            json!({
                "ok": true,
                "path": if relative.is_empty() { "." } else { relative.as_str() },
                "dirs": dirs,
                "files": files,
                "truncated": resp.dirs.len() > 40 || resp.files.len() > 80,
            })
            .to_string()
        }
        Some(resp) => planner_error(resp.error.as_deref().unwrap_or("workspace listing failed")),
        None => planner_error("workspace listing failed"),
    }
}

async fn workspace_read_file(daemon: &Daemon, workspace_root: &str, raw_args: &str) -> String {
    let relative = match planner_relative_path_from_args(raw_args) {
        Ok(path) if !path.is_empty() => path,
        Ok(_) => return planner_error("path must name a file under the workspace"),
        Err(error) => return planner_error(&error),
    };
    let absolute = planner_workspace_path(workspace_root, &relative);
    match crate::daemon::fetch_fs_file(&daemon.url.get_untracked(), &absolute).await {
        Some(resp) if resp.error.is_none() => {
            if !planner_path_is_within_workspace(&resp.path, workspace_root) {
                return planner_error("resolved path is outside the validated workspace");
            }
            if resp.binary {
                return planner_error("file is binary");
            }
            let mut content = resp.content;
            let locally_truncated = content.chars().count() > 20_000;
            if locally_truncated {
                content = content.chars().take(20_000).collect();
            }
            json!({
                "ok": true,
                "path": relative,
                "size": resp.size,
                "truncated": resp.truncated || locally_truncated,
                "content": content,
            })
            .to_string()
        }
        Some(resp) => planner_error(resp.error.as_deref().unwrap_or("file read failed")),
        None => planner_error("file read failed"),
    }
}

fn planner_relative_path_from_args(raw_args: &str) -> Result<String, String> {
    let args: Value = serde_json::from_str(raw_args)
        .map_err(|error| format!("invalid tool arguments JSON: {error}"))?;
    let raw = args
        .pointer("/path")
        .and_then(Value::as_str)
        .ok_or_else(|| "path is required".to_string())?;
    normalize_planner_relative_path(raw)
}

fn normalize_planner_relative_path(raw: &str) -> Result<String, String> {
    let cleaned = raw.trim().replace('\\', "/");
    if cleaned.is_empty() || cleaned == "." {
        return Ok(String::new());
    }
    if cleaned.starts_with('/') || cleaned.starts_with('~') || cleaned.contains('\0') {
        return Err("path must be relative to the validated workspace".into());
    }
    let mut parts = Vec::new();
    for part in cleaned.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err("path must not contain '..'".into());
        }
        parts.push(part);
    }
    let normalized = parts.join("/");
    if normalized.chars().count() > 500 {
        return Err("path exceeds 500 characters".into());
    }
    Ok(normalized)
}

fn planner_workspace_path(workspace_root: &str, relative: &str) -> String {
    if relative.is_empty() {
        workspace_root.trim_end_matches('/').to_string()
    } else {
        format!("{}/{}", workspace_root.trim_end_matches('/'), relative)
    }
}

fn planner_path_is_within_workspace(resolved_path: &str, workspace_root: &str) -> bool {
    let resolved = std::path::Path::new(resolved_path);
    let root = std::path::Path::new(workspace_root);
    !resolved_path.is_empty() && !workspace_root.is_empty() && resolved.starts_with(root)
}

fn planner_error(error: &str) -> String {
    json!({ "ok": false, "error": error }).to_string()
}

fn dispatch_tool(
    daemon: &Daemon,
    session_id: Option<&str>,
    workspace_root: Option<&str>,
    name: &str,
    call_id: String,
    args: Value,
) {
    match name {
        "render_component" => {
            let (component_id, kind, props) = parse_render_args(&args);
            daemon.render_local_component(component_id, kind, props);
            send_tool_output(&call_id, "rendered");
        }
        "list_workspace" | "read_workspace_file" => {
            let Some(workspace_root) = workspace_root.map(str::to_string) else {
                send_tool_output(
                    &call_id,
                    "project tools are unavailable for this chat session",
                );
                return;
            };
            let daemon = daemon.clone();
            let name = name.to_string();
            let raw_args = args.to_string();
            spawn_local(async move {
                let output = match name.as_str() {
                    "list_workspace" => workspace_list(&daemon, &workspace_root, &raw_args).await,
                    "read_workspace_file" => {
                        workspace_read_file(&daemon, &workspace_root, &raw_args).await
                    }
                    _ => unreachable!("matched conversation read-only tool"),
                };
                send_tool_output(&call_id, &output);
            });
        }
        "write_handoff" => {
            let note = args
                .pointer("/note")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let Some(sid) = session_id.map(str::to_string) else {
                send_tool_output(&call_id, "no chat session to hand off to");
                return;
            };
            if note.is_empty() {
                send_tool_output(&call_id, "empty note ignored");
                return;
            }
            let daemon = daemon.clone();
            spawn_local(async move {
                let out = match daemon
                    .append_session_message(&sid, &note, Some("handoff"))
                    .await
                {
                    Ok(()) => "noted",
                    Err(err) => {
                        super::report_status(format!("handoff failed: {err}"));
                        "handoff failed"
                    }
                };
                send_tool_output(&call_id, out);
            });
        }
        _ => send_tool_output(&call_id, "unknown tool"),
    }
}

/// Pull `{component_id?, kind, props}` out of the tool args, tolerating a
/// nested `component` wrapper and filling honest defaults. A generated id
/// keeps repeat renders distinct; the surface's component renderer handles
/// unknown kinds with its existing fallback card.
fn parse_render_args(args: &Value) -> (String, String, Value) {
    let inner = args.pointer("/component").unwrap_or(args);
    let kind = inner
        .pointer("/kind")
        .and_then(Value::as_str)
        .unwrap_or("markdown")
        .to_string();
    let props = inner
        .pointer("/props")
        .cloned()
        .unwrap_or_else(|| inner.clone());
    let component_id = inner
        .pointer("/component_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(fresh_component_id);
    (component_id, kind, props)
}

/// Monotonic per-process component id — unique within a session, which is
/// all the transcript upsert needs. A plain atomic works on wasm (single
/// thread) and native (tests) alike; `js_sys::Date` would panic off-wasm.
fn fresh_component_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("voice-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Answer a tool call: `function_call_output` + a fresh `response.create` so
/// the agent voices the result.
fn send_tool_output(call_id: &str, output: &str) {
    send_event(&json!({
        "type": "conversation.item.create",
        "item": { "type": "function_call_output", "call_id": call_id, "output": output }
    }));
    send_event(&json!({ "type": "response.create" }));
}

fn send_event(event: &Value) {
    SESSION.with(|s| {
        if let Some(session) = s.borrow().as_ref() {
            let _ = session.channel.send_with_str(&event.to_string());
        }
    });
}

/// Promise-backed setTimeout — the ICE-gathering poll's only clock.
async fn sleep_ms(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(win) = web_sys::window() {
            let _ = win.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }
    });
    let _ = JsFuture::from(promise).await;
}

/// Minimal query-value escape for the model id (alphanumerics, `.`, `-`, `_`
/// pass through — exactly the shape of Realtime model ids).
fn urlencode(raw: &str) -> String {
    raw.chars()
        .flat_map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                vec![c]
            } else {
                format!("%{:02X}", c as u32).chars().collect()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dropped_conversation_reconnects_once_and_a_planner_never() {
        assert!(may_reconnect(RealtimeKind::Conversation, false));
        assert!(!may_reconnect(RealtimeKind::Conversation, true));
        assert!(!may_reconnect(RealtimeKind::Planner, false));
    }

    fn assert_arc_rw_signal<T>(_signal: ArcRwSignal<T>) {}

    #[test]
    fn connect_generation_begin_attempt_is_current_and_cancel_only_invalidates_that_instance() {
        let generation = ConnectGeneration::default();
        let other_generation = ConnectGeneration::default();

        let attempt = generation.begin();
        let other_attempt = other_generation.begin();

        assert!(generation.is_current(attempt));
        assert!(other_generation.is_current(other_attempt));

        generation.cancel();

        assert!(!generation.is_current(attempt));
        assert!(
            other_generation.is_current(other_attempt),
            "cancelling one realtime connector must not invalidate an unrelated instance"
        );
    }

    #[test]
    fn connect_generation_second_begin_invalidates_first_attempt_and_becomes_current() {
        let generation = ConnectGeneration::default();

        let first = generation.begin();
        let second = generation.begin();

        assert!(!generation.is_current(first));
        assert!(generation.is_current(second));
    }

    #[test]
    fn connect_generation_stale_attempt_cannot_publish_after_cancel() {
        let generation = ConnectGeneration::default();
        let attempt = generation.begin();
        let published = Cell::new(false);

        generation.cancel();

        let did_publish = generation.publish_if_current(attempt, || published.set(true));

        assert!(!did_publish);
        assert!(!published.get());
    }

    #[test]
    fn level_meter_teardown_takes_latest_rescheduled_animation_frame_handle_once() {
        let handle = LevelMeterRafHandle::new(4);
        let frame_owner = handle.clone();

        frame_owner.replace_after_frame(9);

        assert_eq!(handle.take_for_teardown(), Some(9));
        assert_eq!(handle.take_for_teardown(), None);
    }

    #[test]
    fn process_wide_realtime_status_signals_are_owner_independent_arc_rw_signals() {
        assert_arc_rw_signal::<RealtimeStage>(stage());
        assert_arc_rw_signal::<f32>(level());
        assert_arc_rw_signal::<Option<String>>(last_error());
    }

    #[test]
    fn realtime_reply_deltas_stream_into_one_assistant_turn_and_done_repairs_text() {
        let mut turns = vec![Turn::user("existing question")];

        apply_realtime_reply_text(&mut turns, "item-1", "Hello", false);
        apply_realtime_reply_text(&mut turns, "item-1", " world", false);

        assert_eq!(turns.len(), 2);
        assert_eq!(turns[1].role, Role::Assistant);
        assert_eq!(turns[1].turn_id.as_deref(), Some("voice-realtime:item-1"));
        let Block::Text(streamed) = &turns[1].blocks[0] else {
            panic!("realtime reply must render as text");
        };
        assert_eq!(streamed, "Hello world");

        // The authoritative done transcript replaces rather than appends, so a
        // missing or duplicated data-channel delta cannot corrupt the bubble.
        apply_realtime_reply_text(&mut turns, "item-1", "Hello, world.", true);
        let Block::Text(done) = &turns[1].blocks[0] else {
            panic!("realtime reply must stay text");
        };
        assert_eq!(done, "Hello, world.");

        apply_realtime_reply_text(&mut turns, "item-2", "Next reply", false);
        assert_eq!(turns.len(), 3);
        assert_eq!(turns[2].turn_id.as_deref(), Some("voice-realtime:item-2"));
    }

    #[test]
    fn realtime_reply_event_identity_prefers_item_and_falls_back_to_response() {
        assert_eq!(
            realtime_reply_id(&json!({"item_id": "item", "response_id": "response"})).as_deref(),
            Some("item")
        );
        assert_eq!(
            realtime_reply_id(&json!({"response_id": "response"})).as_deref(),
            Some("response")
        );
        assert_eq!(realtime_reply_id(&json!({"item_id": ""})), None);
    }

    #[test]
    fn render_args_accept_flat_and_nested_shapes() {
        let flat = json!({ "component_id": "a", "kind": "table", "props": { "rows": [] } });
        let (id, kind, props) = parse_render_args(&flat);
        assert_eq!((id.as_str(), kind.as_str()), ("a", "table"));
        assert_eq!(props, json!({ "rows": [] }));

        let nested = json!({ "component": { "kind": "kanban", "props": { "cols": 3 } } });
        let (id, kind, props) = parse_render_args(&nested);
        assert!(id.starts_with("voice-"));
        assert_eq!(kind, "kanban");
        assert_eq!(props, json!({ "cols": 3 }));
    }

    #[test]
    fn render_args_degrade_to_markdown_with_whole_args_as_props() {
        let loose = json!({ "text": "hello" });
        let (_, kind, props) = parse_render_args(&loose);
        assert_eq!(kind, "markdown");
        assert_eq!(props, loose);
    }

    #[test]
    fn failed_start_error_stays_visible_and_retryable_in_menu_entry() {
        // Wished-for production seam: realtime startup failures should be stored
        // and folded into the voice menu's realtime entry instead of disappearing
        // into the transient shared status line.
        let failed = super::voice_menu_realtime_entry(
            RealtimeStage::Off,
            Some("microphone permission denied"),
        );
        assert_eq!(failed.label, "Retry voice chat");
        assert_eq!(
            failed.visible_error.as_deref(),
            Some("microphone permission denied")
        );
        assert!(failed.retryable);
        assert!(!failed.active);

        let live = super::voice_menu_realtime_entry(RealtimeStage::Live, Some("stale failure"));
        assert_eq!(live.label, "End voice chat");
        assert_eq!(live.visible_error, None);
        assert!(!live.retryable);
        assert!(live.active);
    }

    #[test]
    fn user_facing_realtime_error_hides_secret_mint_transport_json() {
        let raw_secret_mint_error = r#"secret mint failed: {"error":"no OpenAI credential configured (OCEAN_OPENAI_API_KEY / OPENAI_API_KEY / auth.json)"}"#;

        assert_eq!(
            super::user_facing_realtime_error(raw_secret_mint_error),
            "Voice chat needs an OpenAI API key."
        );
        for (raw, shown) in [
            (
                r#"realtime session failed: {"error":"This chat stays."}"#,
                "This chat stays.",
            ),
            ("no microphone", "no microphone"),
            ("odd {", "odd {"),
        ] {
            assert_eq!(super::user_facing_realtime_error(raw), shown);
        }
    }

    #[test]
    fn urlencode_passes_model_ids_untouched() {
        assert_eq!(urlencode("gpt-realtime-2"), "gpt-realtime-2");
        assert_eq!(urlencode("a b"), "a%20b");
    }

    fn valid_planner_args() -> String {
        json!({
            "title": "Plan",
            "problem": "Need a safe plan",
            "users": [],
            "goals": ["Review"],
            "non_goals": [],
            "requirements": [],
            "acceptance_criteria": [],
            "constraints": [],
            "open_questions": []
        })
        .to_string()
    }

    #[test]
    fn planner_proposal_validator_accepts_only_strict_propose_handoff() {
        let proposal = validate_planner_tool_call("propose_handoff", &valid_planner_args())
            .expect("valid strict proposal");
        assert_eq!(proposal.title, "Plan");

        for unavailable in ["render_component", "write_handoff", "", "propose_handofff"] {
            assert!(validate_planner_tool_call(unavailable, &valid_planner_args()).is_err());
        }
        assert!(validate_planner_tool_call("propose_handoff", "not json").is_err());
        let mut unknown: Value = serde_json::from_str(&valid_planner_args()).unwrap();
        unknown["unknown"] = json!(true);
        assert!(validate_planner_tool_call("propose_handoff", &unknown.to_string()).is_err());
    }

    #[test]
    fn planner_workspace_paths_are_relative_and_normalized() {
        assert_eq!(normalize_planner_relative_path("."), Ok(String::new()));
        assert_eq!(
            normalize_planner_relative_path("docs/./README.md"),
            Ok("docs/README.md".into())
        );
        assert_eq!(
            normalize_planner_relative_path("docs\\README.md"),
            Ok("docs/README.md".into())
        );
        assert!(normalize_planner_relative_path("/etc/passwd").is_err());
        assert!(normalize_planner_relative_path("~/secret").is_err());
        assert!(normalize_planner_relative_path("docs/../secret").is_err());
    }

    #[test]
    fn planner_workspace_tool_args_require_path() {
        assert_eq!(
            planner_relative_path_from_args(r#"{"path":"docs"}"#),
            Ok("docs".into())
        );
        assert!(planner_relative_path_from_args(r#"{"path":".."}"#).is_err());
        assert!(planner_relative_path_from_args(r#"{}"#).is_err());
        assert!(planner_relative_path_from_args("not json").is_err());
    }

    #[test]
    fn planner_workspace_path_stays_under_context_root() {
        assert_eq!(planner_workspace_path("/repo/", "docs"), "/repo/docs");
        assert_eq!(planner_workspace_path("/repo/", ""), "/repo");
        assert!(planner_path_is_within_workspace(
            "/repo/docs/README.md",
            "/repo"
        ));
        assert!(planner_path_is_within_workspace("/repo", "/repo"));
        assert!(!planner_path_is_within_workspace("/repo-secret", "/repo"));
        assert!(!planner_path_is_within_workspace(
            "/home/user/secret",
            "/repo"
        ));
        assert!(!planner_path_is_within_workspace("", "/repo"));
    }

    #[test]
    fn planner_error_output_is_json() {
        let out: Value = serde_json::from_str(&planner_error("nope")).unwrap();
        assert_eq!(out, json!({"ok": false, "error": "nope"}));
    }

    #[test]
    fn realtime_kind_signal_is_owner_independent() {
        assert_arc_rw_signal::<Option<RealtimeKind>>(active_kind());
    }
}
