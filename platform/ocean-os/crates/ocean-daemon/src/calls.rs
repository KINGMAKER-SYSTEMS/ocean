//! Call HTTP adapters, LiveKit room tokens, session leases, task wiring and isolated voice turns.

use super::{
    build_prompt_control, emit_session_changed, turn_log, AgentSessionId, AppState, BusSink,
    CancellationToken, DurableTurnGuard, PermissionMode, PromptRequest, SessionId, Uuid,
};
use crate::model_roles::voice_default_model;
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    Json,
};
use ocean_core::{OceanEvent, RoomKey};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Env var holding the operator's LiveKit **publish** capability secret
/// (OCEAN-220, P0). A request to `POST /v1/rooms/{room_id}/livekit-token` only
/// receives a publish-capable token if it presents this exact value (bearer
/// `Authorization` or `x-ocean-publish-token`); otherwise it gets a
/// subscribe/listen-only token. Unset ⇒ NO HTTP caller can publish (fail-closed)
/// — the in-process call lane is unaffected because it never hits this route.
pub(super) const PUBLISH_TOKEN_ENV: &str = "OCEAN_LIVEKIT_PUBLISH_TOKEN";

/// The `call:` key prefix marks a server-authored call/meeting room: created by
/// the call lifecycle (`CallStarted`) or the inbound webhook (`JoinCall`), never
/// by a wire client. These are the sensitive rooms a live call runs in, so the
/// token route refuses to mint for a `call:` room the server didn't author
/// (OCEAN-220).
const CALL_ROOM_PREFIX: &str = "call:";

/// Decide whether this request is entitled to a PUBLISH grant (OCEAN-220, P0).
///
/// Publish = the right to inject audio/video into the room, so it is gated on
/// proof the caller is the operator: a server-side secret (`OCEAN_LIVEKIT_PUBLISH_TOKEN`)
/// presented as `Authorization: Bearer <token>` or `x-ocean-publish-token: <token>`,
/// compared in constant time (the same primitive OCEAN-185 uses for permission
/// decisions). Default-deny: no env configured, or a missing/wrong header, and
/// the caller gets [`ocean_call::PublishGrant::Deny`] (a listen-only token).
///
/// This is the OCEAN-160 move applied to publish: the wire `can_publish` flag is
/// inert; the capability is resolved purely from operator policy here.
pub(super) fn resolve_publish_grant(headers: &HeaderMap) -> ocean_call::PublishGrant {
    // No operator secret configured → no HTTP caller may publish. Fail-closed.
    let Some(expected) = std::env::var(PUBLISH_TOKEN_ENV)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return ocean_call::PublishGrant::Deny;
    };

    let presented = headers
        .get("x-ocean-publish-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            // `Authorization: Bearer <token>` form.
            headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });

    if ocean_core::decision_token_matches(Some(expected.as_str()), presented) {
        ocean_call::PublishGrant::Allow
    } else {
        // Secret is set but the caller didn't present a matching one: deny
        // publish (still allowed to subscribe). Never log the token value.
        if presented.is_some() {
            tracing::warn!(
                "livekit-token: publish denied — invalid publish capability token (OCEAN-220)"
            );
        }
        ocean_call::PublishGrant::Deny
    }
}

/// Whether a token may be minted for `room_id` given the room store (OCEAN-220,
/// P0 — gate 1, the existence check).
///
/// - A `call:` room is server-authored (created only by the call lifecycle /
///   inbound webhook). We mint ONLY if such a room currently EXISTS and is OPEN
///   in the store — a closed or never-created call room is refused, so a caller
///   cannot fabricate a token for an arbitrary in-progress call id.
/// - Any other room id (the operator's own `project:`/surface spaces, opened
///   ad-hoc by the local surface and created lazily by LiveKit on first join) is
///   allowed through this gate — existence-gating them would break the legitimate
///   "open a fresh surface room" flow, and they are not call-eavesdrop targets.
///   Publish into them is still independently gated by [`resolve_publish_grant`].
pub(super) fn call_room_token_allowed(store: &ocean_store::RoomReader, room_id: &str) -> bool {
    if !room_id.starts_with(CALL_ROOM_PREFIX) {
        return true;
    }
    let key = RoomKey::new(room_id);
    // `is_open`, not `get`: this gate runs on every LiveKit token mint and
    // only ever asked a boolean, which `get` answered by decoding the room's
    // oldest MAX_TRANSCRIPT_LIMIT transcript rows.
    matches!(store.is_open(&key), Ok(true))
}

/// `POST /v1/rooms/{room_id}/livekit-token` — mint a LiveKit join token for a
/// room (OCEAN-137), AUTHORIZED (OCEAN-220, P0).
///
/// This is the path the ocean-surface proxy and web surface call to get a JWT
/// for the `livekit-client` SDK. Reuses the LiveKit credentials + token signing
/// in `ocean_call::token` (just the three LiveKit auth vars; no Twilio SIP trunk
/// needed). If those aren't configured, returns a clean 503 the surface renders
/// as a degraded error — never a 404. The response is `{ ok, url, token, room }`,
/// the shape the web bridge decodes.
///
/// ## Authorization (OCEAN-220, P0)
///
/// The original route signed a 6-hour `room_join` JWT for ANY caller-supplied
/// `room_id`, with client-controlled `can_publish`/identity, with ZERO check
/// that the requester was entitled to that room. Any local process (CORS does
/// not gate non-browser clients; `OCEAN_BIND` can expose off-loopback) could
/// mint publish credentials into an in-progress call. Two server-side gates
/// close that, matching how the rest of the daemon does authz:
///
/// 1. **Existence-gate for `call:` rooms.** A `call:` room is server-authored
///    (the call lifecycle / inbound webhook create it). We refuse to mint for a
///    `call:` room that does not EXIST and is not OPEN in the room store (404,
///    the same `UnknownRoom` shape the other room routes use). So a caller can
///    no longer fabricate a token for an arbitrary live-call room id. Non-`call:`
///    rooms (the operator's own `project:`/surface spaces, opened ad-hoc by the
///    local surface) are not existence-gated — that would break the legitimate
///    "open a fresh surface room" flow, and they are not call-eavesdrop targets.
///
/// 2. **Publish is server-derived, never wire-trusted.** `req.can_publish` is
///    ignored (OCEAN-160 pattern). A token is publish-capable ONLY if the caller
///    proves operator entitlement via `OCEAN_LIVEKIT_PUBLISH_TOKEN` (see
///    [`resolve_publish_grant`]); otherwise it is subscribe/listen-only. So an
///    unauthorized caller, even for a room it is allowed to observe, can never
///    inject media.
///
/// This establishes: "no HTTP caller mints publish creds for any room without
/// the operator secret, and none mints any token for an unknown call room." It
/// is intentionally NOT full per-identity room membership (the route carries no
/// authenticated session to bind to, unlike `agent_turn`); that is the documented
/// next step. The in-process call lane is unaffected (it never hits this route).
pub(super) async fn room_livekit_token(
    State(state): State<AppState>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    body: Option<Json<ocean_call::LiveKitTokenRequest>>,
) -> (StatusCode, Json<serde_json::Value>) {
    let room_id_trimmed = room_id.trim();
    if room_id_trimmed.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "room_id is empty" })),
        );
    }

    // OCEAN-220 gate 1: a `call:` room must be one the SERVER authored and that
    // is still open. Minting for an unknown/closed call room is refused (404),
    // so a caller cannot get any token for an arbitrary in-progress call id.
    let call_room_known = state
        .rooms
        .read(|store| call_room_token_allowed(store, room_id_trimmed));
    if !call_room_known {
        tracing::warn!(
            room = %room_id_trimmed,
            "rejected livekit-token: unknown/closed call room (OCEAN-220)"
        );
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "ok": false,
                "error": format!("no open room '{room_id_trimmed}'"),
            })),
        );
    }

    // A missing/empty body is fine — identity falls back, subscribe defaults on.
    let req = body.map(|Json(r)| r).unwrap_or_default();

    // OCEAN-220 gate 2: publish is decided HERE from operator policy, never from
    // the wire `req.can_publish`.
    let publish = resolve_publish_grant(&headers);

    let config = match ocean_call::LiveKitTokenConfig::from_env() {
        Ok(c) => c,
        Err(missing) => {
            // Creds aren't provisioned — not a code failure. Clean 503 with a
            // typed error the surface already handles (OCEAN-123), not a 404.
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "ok": false,
                    "error": "LiveKit not configured",
                    "blocked_on": "livekit not configured",
                    "missing": missing,
                    "needed_env": ["LIVEKIT_URL", "LIVEKIT_API_KEY", "LIVEKIT_API_SECRET"],
                })),
            );
        }
    };

    match ocean_call::mint_join_token(&config, room_id_trimmed, &req, publish) {
        Ok(resp) => (
            StatusCode::OK,
            Json(serde_json::to_value(resp).unwrap_or_else(
                |_| json!({ "ok": false, "error": "failed to encode token response" }),
            )),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        ),
    }
}

/// The active lane's [`ocean_call::TurnRunner`]: runs one ephemeral agent turn
/// over a wake command and returns the assistant's reply text for TTS.
///
/// It drives the *same* `AgentRuntime` every other turn uses, but call answers
/// are deliberately fail-closed: Voice profile, `yolo: false`, and zero tools.
/// The turn lives in its own throwaway session per call (`call:<room>`), tagged `client_type =
/// "call-voice"`, so a call never pollutes a user's chat session. The reply is
/// `res.stdout`, the full assistant text the runtime already streamed, cleaned
/// up for speech.
///
/// Only constructed in the live (`livekit-tap`) build — the wake/answer lane is
/// part of the live audio loop — so the default build allows it as dead code.
#[cfg_attr(not(feature = "livekit-tap"), allow(dead_code))]
pub(super) struct DaemonTurnRunner {
    state: AppState,
    /// Per-call session id, lazily created on the first answer so a call that
    /// never triggers the active lane never creates a session.
    pub(super) session_id: Option<SessionId>,
    cwd: String,
    room_label: String,
}

#[cfg_attr(not(feature = "livekit-tap"), allow(dead_code))]
impl DaemonTurnRunner {
    pub(super) fn new(state: AppState, room_label: String) -> Self {
        // Voice answers run in the daemon's own workspace — they read context
        // and talk, not edit a user's repo. `OCEAN_CALL_CWD` overrides.
        let cwd = std::env::var("OCEAN_CALL_CWD")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| ".".to_string())
            });
        Self {
            state,
            session_id: None,
            cwd,
            room_label,
        }
    }
}

#[async_trait::async_trait]
impl ocean_call::TurnRunner for DaemonTurnRunner {
    async fn run(&mut self, command: &str) -> anyhow::Result<String> {
        let is_new = self.session_id.is_none();
        let session_id = *self.session_id.get_or_insert_with(SessionId::new_v4);
        let request_id = Uuid::new_v4();
        let cancel = CancellationToken::new();

        // Call voice cannot present or answer permission prompts. Ignore global
        // and persisted YOLO and enforce a fail-closed zero-tools posture.
        let control = build_prompt_control(
            &self.state,
            request_id,
            Some(session_id),
            PermissionMode::Manual,
            cancel,
            None,
        )
        .without_tools()
        // Ocean itself hears whoever is on the line, so this needs no other proof.
        .with_person(true)
        // A voice model that names nothing leaves the call on the global one.
        .with_agent_model(
            voice_default_model(Some("call-voice"), &self.state.roles)
                .filter(|model| self.state.runtime.model_is_routable(model))
                .map(str::to_string),
        );

        let prompt_req = PromptRequest {
            prompt: command.to_string(),
            images: None,
            request_id: Some(request_id),
            session_id: Some(session_id),
            create_if_missing: is_new,
            max_turns: None,
            yolo: false,
            cwd: self.cwd.clone(),
            project_id: None,
            client_type: Some("call-voice".to_string()),
            decision_token: None,
        };

        let session_lease = self
            .state
            .runtime
            .session_operation_soon(session_id)
            .await
            .map_err(|_| anyhow::anyhow!("call session already has an active operation"))?;
        let session_lease = Arc::new(session_lease);
        let mut durable = DurableTurnGuard::admit_with_provenance(
            &self.state.runtime,
            &session_lease,
            &prompt_req,
            ocean_agent::TurnProvenance {
                origin: Some(ocean_core::TURN_ORIGIN_CALL.to_owned()),
                ..Default::default()
            },
        )
        .map_err(anyhow::Error::msg)?;
        emit_session_changed(&self.state.agent_events, AgentSessionId(session_id));
        tracing::info!(
            room = %self.room_label,
            %session_id,
            "call active lane: running agent turn for wake answer"
        );
        let res = self
            .state
            .runtime
            .prompt_with_lease(prompt_req, control, &session_lease)
            .await;
        durable.finish(&res);
        turn_log::finished(request_id, &res, None);
        emit_session_changed(&self.state.agent_events, AgentSessionId(session_id));
        if res.ok {
            Ok(ocean_core::speech::speakable(&res.stdout))
        } else {
            // The call lane logs this, and `stderr` can quote a hook or a provider.
            anyhow::bail!("agent turn failed: {}", res.stop_reason)
        }
    }
}

/// One generation of room ownership, including the no-tap lifecycle fallback.
pub(super) struct CallSessionReservation {
    id: Uuid,
    awaiting_room_finished: bool,
    finished: bool,
}

/// Owns a room from admission (before an outbound dial awaits) through task
/// teardown. Drop also releases failed dials, panicked, or cancelled tasks.
pub(super) struct CallSessionLease {
    rooms: Arc<Mutex<HashMap<String, CallSessionReservation>>>,
    room: String,
    id: Uuid,
    release_on_drop: bool,
}

impl Drop for CallSessionLease {
    fn drop(&mut self) {
        if self.release_on_drop {
            let mut rooms = self.rooms.lock().unwrap();
            if rooms
                .get(&self.room)
                .is_some_and(|entry| entry.id == self.id)
            {
                rooms.remove(&self.room);
            }
        }
    }
}

impl CallSessionLease {
    /// No tap owns teardown (feature/config unavailable). Keep the admission
    /// fence until LiveKit ends the room rather than reopening it on redelivery.
    pub(super) fn await_room_finished(mut self) {
        let mut rooms = self.rooms.lock().unwrap();
        if let Some(entry) = rooms
            .get_mut(&self.room)
            .filter(|entry| entry.id == self.id)
        {
            if entry.finished {
                // room_finished raced dial/setup; there will be no later signal.
                rooms.remove(&self.room);
            } else {
                entry.awaiting_room_finished = true;
            }
        }
        self.release_on_drop = false;
    }
}

pub(super) fn finish_call_session(state: &AppState, room: &str) {
    let mut rooms = state.call_sessions.lock().unwrap();
    // An in-flight dial or live tap still owns its lease. Do not admit a second
    // tap until that owner actually exits, even if room_finished arrived first.
    if let Some(entry) = rooms.get_mut(room) {
        entry.finished = true;
        if entry.awaiting_room_finished {
            rooms.remove(room);
        }
    }
}

pub(super) fn begin_call_session(
    state: &AppState,
    room: &str,
    participants: Vec<String>,
) -> Option<CallSessionLease> {
    let mut rooms = state.call_sessions.lock().unwrap();
    if rooms.contains_key(room) {
        return None;
    }
    let id = Uuid::new_v4();
    rooms.insert(
        room.to_string(),
        CallSessionReservation {
            id,
            awaiting_room_finished: false,
            finished: false,
        },
    );
    state.events.emit(ocean_core::EventEnvelope::new(
        ocean_core::OceanEvent::CallStarted {
            call_id: room.to_string(),
            room_id: room.to_string(),
            participants,
        },
    ));
    Some(CallSessionLease {
        rooms: state.call_sessions.clone(),
        room: room.to_string(),
        id,
        release_on_drop: true,
    })
}

/// Demo: run the ocean-call orchestrator over a scripted transcript and emit
/// the real call events (CallStarted/Transcript/Task/Summary/Ended) onto the
/// SSE rail. Proves the daemon→orchestrator→EventBus path end to end WITHOUT
/// any Twilio/LiveKit account — the live `place_call` path is gated on those.
pub(super) async fn call_demo(State(state): State<AppState>) -> Json<serde_json::Value> {
    use ocean_call::{
        CallSession, EventSink, Summarizer, SummaryPolicy, TranscriptSegment, WakeGate,
    };

    // Mint a unique `call:<uuid>` room so each demo run produces a fresh,
    // independently-queryable transcript (a fixed key would collide on the second
    // run). The same key is announced via CallStarted and returned below so the
    // caller can read it back at GET /v1/rooms/persistent/{room}/transcript.
    let room = format!("call:{}", Uuid::new_v4());
    // Persistence-enabled sink: events both stream onto the SSE rail AND land in
    // the durable room store (OCEAN-170), so the demo transcript survives a
    // restart with no LiveKit/Twilio account in the loop. Counter-shared
    // (OCEAN-255): dropped writes fold into `/health`'s `persist_failures_total`.
    let mut sink = BusSink::with_persistence_counter(
        state.events.clone(),
        state.rooms.clone(),
        state.persist_failures.clone(),
    );
    let mut session = CallSession::new(
        format!("demo-{}", Uuid::new_v4()),
        Summarizer::new(SummaryPolicy {
            every_n_segments: 3,
            silence_ms: 15_000,
        }),
        WakeGate::new(false, 2_000),
    );

    session.start(&mut sink, &room, vec!["sip:+17035081859".into()]);
    let script = [
        ("caller", "hey thanks for jumping on", 0u64),
        ("caller", "so for the Warner Q3 push", 2_000),
        ("caller", "I'll send the master to Atlantic tonight", 4_000),
        (
            "caller",
            "and we need to verify the toll-free number by Friday",
            7_000,
        ),
        ("caller", "hey Ocean what did we just agree to", 10_000),
    ];
    for (speaker, text, ms) in script {
        let outcome =
            session.on_segment(TranscriptSegment::final_(speaker, text, ms), ms, &mut sink);
        // Offline demo path: there's no agent runtime here to run the real summary
        // turn (that lives in the live `run_call_session` loop), so the debounced
        // raw transcript is emitted directly as the summary to exercise the
        // persistence path. The live call path produces an LLM summary instead.
        if let Some(transcript) = outcome.summary_due {
            sink.emit(OceanEvent::CallSummaryUpdated {
                summary: transcript,
                as_of_ms: ms,
            });
        }
    }
    session.end(&mut sink, 12_000);

    Json(json!({
        "ok": true,
        "room": room,
        "streaming_on": "/v1/events",
        "transcript_at": format!("/v1/rooms/persistent/{room}/transcript"),
    }))
}

#[derive(serde::Deserialize)]
pub(super) struct PlaceCallRequest {
    /// Number to dial; any common format (normalized to E.164 server-side).
    pub(super) to: String,
}

/// Place a real outbound call. The operator's trigger: POST { "to": "..." }.
///
/// If the SIP/LiveKit env is configured (LIVEKIT_URL/_API_KEY/_API_SECRET +
/// OCEAN_CALL_OUTBOUND_TRUNK + OCEAN_CALL_CALLER_NUMBER), this mints a call
/// room and dials via the verified LiveKit SIP bridge. If not, it returns 503
/// naming exactly what's unset — so the only thing between here and a ringing
/// phone is John's Twilio upgrade + LiveKit Cloud account, and the error says so.
pub(super) async fn call_place(
    State(state): State<AppState>,
    Json(req): Json<PlaceCallRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
    use ocean_call::{normalize_e164, CallBridge, LiveKitSipBridge, SipConfig};

    let Some(dialed) = normalize_e164(&req.to) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("not a valid phone number: {}", req.to) })),
        );
    };

    let config = match SipConfig::from_env() {
        Ok(c) => c,
        Err(missing) => {
            // Not a code failure — the account/creds aren't provisioned yet.
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "ok": false,
                    "blocked_on": "telephony not configured",
                    "missing": missing,
                    "needed_env": [
                        "LIVEKIT_URL", "LIVEKIT_API_KEY", "LIVEKIT_API_SECRET",
                        "OCEAN_CALL_OUTBOUND_TRUNK", "OCEAN_CALL_CALLER_NUMBER"
                    ],
                    "note": "Requires a LiveKit Cloud account + a Twilio SIP trunk (paid). Once set, this route dials for real."
                })),
            );
        }
    };

    let bridge = match LiveKitSipBridge::new(config) {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "ok": false, "error": e })),
            );
        }
    };

    // Mint a call room and emit CallStarted so subscribers see the attempt.
    let room = format!("call:{}", Uuid::new_v4());
    let lease = begin_call_session(&state, &room, vec![format!("sip:{dialed}")])
        .expect("new outbound room is unique");

    match bridge.place_call(&dialed, &room).await {
        Ok(call) => {
            // Dial accepted — spawn the running call-session task so audio →
            // STT → orchestrator → TTS starts the moment the room has media.
            // (Inert without the `livekit-tap` feature / live creds; logs why.)
            spawn_call_session(&state, &call.room, vec![format!("sip:{dialed}")], lease);
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "dialed": call.dialed,
                    "room": call.room,
                    "participant_id": call.participant_id,
                    "streaming_on": "/v1/events"
                })),
            )
        }
        Err(e) => {
            // Balance the lifecycle: we already emitted CallStarted, so a failed
            // dial MUST emit CallEnded or subscribers (TUI/surface) are left with
            // a phantom call stuck "in progress" forever.
            state.events.emit(ocean_core::EventEnvelope::new(
                ocean_core::OceanEvent::CallEnded {
                    call_id: room.clone(),
                    duration_ms: 0,
                },
            ));
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": format!("dial failed: {e}") })),
            )
        }
    }
}

/// Map a decided [`ocean_call::WebhookAction`] to the lifecycle event (if any)
/// the daemon must emit. Split out from the handler so the mapping is unit
/// testable without LiveKit signatures or `AppState`:
///   - `JoinCall`  → `CallStarted` (room appeared; pipeline should attach)
///   - `EndCall`   → `CallEnded`   (room finished — clean hangup, crash, or
///     partition — so the call lifecycle MUST close or the TUI/surface shows
///     a phantom "in progress" call forever; OCEAN-207)
///   - `Ignore`    → `None`        (non-call room / non-lifecycle event)
///
/// The room name is threaded through as the `call_id` so subscribers correlate
/// the end with the start. Emitting `CallEnded` for a `call_*`/`call:` room that
/// ended is always correct and idempotent; non-call rooms never reach here
/// because `decide` already returns `Ignore` for them.
pub(super) fn webhook_action_to_event(
    action: ocean_call::WebhookAction,
) -> Option<ocean_core::OceanEvent> {
    match action {
        ocean_call::WebhookAction::JoinCall { room } => Some(ocean_core::OceanEvent::CallStarted {
            call_id: room.clone(),
            room_id: room,
            participants: vec![],
        }),
        ocean_call::WebhookAction::EndCall { room } => Some(ocean_core::OceanEvent::CallEnded {
            call_id: room,
            duration_ms: 0,
        }),
        ocean_call::WebhookAction::Ignore => None,
    }
}

/// LiveKit webhook receiver. LiveKit POSTs room lifecycle events here; we
/// verify the signature, and on a `room_started` for a `call_` room emit
/// CallStarted (and CallEnded on `room_finished`) onto the SSE rail. This is
/// the trigger that lets an INBOUND call (someone dialing Ocean's number, which
/// SIP-routes into a call_<caller>_<random> room) reach the pipeline.
///
/// The live room-audio tap (room_tap::live) needs the native `livekit-tap`
/// feature; this endpoint proves the reception + lifecycle path without it, so
/// a real call already produces call_started/call_ended on /v1/events.
pub(super) async fn call_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: String,
) -> (StatusCode, Json<serde_json::Value>) {
    let (Ok(api_key), Ok(api_secret)) = (
        std::env::var("LIVEKIT_API_KEY"),
        std::env::var("LIVEKIT_API_SECRET"),
    ) else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "ok": false, "error": "LIVEKIT_API_KEY/SECRET not set" })),
        );
    };
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();

    match ocean_call::verify_and_decide(&api_key, &api_secret, &body, auth) {
        Ok(action @ ocean_call::WebhookAction::JoinCall { .. }) => {
            let room = match &action {
                ocean_call::WebhookAction::JoinCall { room } => room.clone(),
                _ => unreachable!(),
            };
            if let Some(lease) = begin_call_session(&state, &room, vec![]) {
                tracing::info!(%room, "call room started");
                spawn_call_session(&state, &room, vec![], lease);
            }
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "action": "join", "room": room })),
            )
        }
        Ok(action @ ocean_call::WebhookAction::EndCall { .. }) => {
            let room = match &action {
                ocean_call::WebhookAction::EndCall { room } => room.clone(),
                _ => unreachable!(),
            };
            if let Some(event) = webhook_action_to_event(action) {
                state.events.emit(ocean_core::EventEnvelope::new(event));
            }
            finish_call_session(&state, &room);
            tracing::info!(%room, "call room finished — emitting CallEnded");
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "action": "end", "room": room })),
            )
        }
        Ok(ocean_call::WebhookAction::Ignore) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "action": "ignore" })),
        ),
        Err(e) => {
            // Verification failed — do NOT act. Log and 200 so LiveKit doesn't retry-storm.
            tracing::warn!(error = %e, "rejected livekit webhook");
            (
                StatusCode::OK,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
        }
    }
}

/// Spawn the long-running per-call session task: audio tap → STT → orchestrator
/// → (wake) agent turn → TTS, with every event forwarded onto the SSE rail via
/// [`super::BusSink`] (so transcripts both stream and, once OCEAN-170 is in, persist).
///
/// This is the running wiring the call pipeline was missing. It is called from
/// [`call_place`] (outbound) and [`call_webhook`] (inbound) right after the room
/// exists. The heavy *live* leg — joining the LiveKit room and pumping native
/// WebRTC PCM — is compiled only under the `livekit-tap` feature; the default
/// daemon build keeps this function present but inert (it logs that the live tap
/// isn't compiled in), so `cargo build -p ocean-daemon` never needs native libs.
///
/// Activation in the live build is further gated on `LIVEKIT_URL` + a join token
/// (minted via the existing `ocean_call::token`) and `XAI_API_KEY` for STT; when
/// those aren't set it logs and returns without spawning, exactly like the dial
/// path returns 503 — the only thing between here and a live call is the creds.
pub(super) fn spawn_call_session(
    state: &AppState,
    room: &str,
    participants: Vec<String>,
    lease: CallSessionLease,
) {
    let _ = participants; // used by the live arm below
    #[cfg(not(feature = "livekit-tap"))]
    {
        let _ = (state, room);
        // No task will end this lifecycle; room_finished releases it instead.
        lease.await_room_finished();
        tracing::info!(
            room = %room,
            "call-session task not spawned: live LiveKit tap requires the \
             `livekit-tap` feature (native WebRTC). Lifecycle + scripted demo \
             paths still emit on /v1/events; build with --features livekit-tap \
             and set LIVEKIT_*/XAI_API_KEY to activate the live audio loop."
        );
    }

    #[cfg(feature = "livekit-tap")]
    {
        use ocean_call::session_task::live::{default_tts_synth, LiveKitFrameSource, LiveKitVoice};
        use ocean_call::{
            run_call_session, CallSession, Summarizer, SummaryPolicy, UtterancePolicy, WakeGate,
        };

        // Live activation needs LiveKit creds (to mint a tap token) + an STT key.
        let token_config = match ocean_call::LiveKitTokenConfig::from_env() {
            Ok(c) => c,
            Err(missing) => {
                tracing::info!(
                    room = %room,
                    missing = %missing,
                    "call-session task not spawned: LiveKit not configured"
                );
                lease.await_room_finished();
                return;
            }
        };

        // STT provider selection (OCEAN-242): with `DEEPGRAM_API_KEY` set (and the
        // `deepgram-stt` feature compiled) the call runs the *streaming* loop —
        // live socket, real-time interims, barge-in onset. Otherwise it runs the
        // verified *batch* xAI loop, which needs `XAI_API_KEY`. The active-lane TTS
        // uses `XAI_API_KEY` in both modes (silence fallback if unset / xai-tts off).
        let deepgram_key = std::env::var("DEEPGRAM_API_KEY")
            .ok()
            .filter(|k| !k.trim().is_empty());
        let xai_key = std::env::var("XAI_API_KEY")
            .ok()
            .filter(|k| !k.trim().is_empty());

        // `use_streaming` is only ever true when the streaming provider is actually
        // compiled in; without the feature the daemon always takes the batch arm.
        #[cfg(feature = "deepgram-stt")]
        let use_streaming = deepgram_key.is_some();
        #[cfg(not(feature = "deepgram-stt"))]
        let use_streaming = false;
        #[cfg(not(feature = "deepgram-stt"))]
        let _ = &deepgram_key; // referenced only under the deepgram-stt arm

        // STT credentials gate. Streaming is entitled by `DEEPGRAM_API_KEY`; batch
        // by `XAI_API_KEY`. If neither path has its key, don't spawn — exactly like
        // the dial path returning 503 when unconfigured.
        if !use_streaming && xai_key.is_none() {
            tracing::info!(
                room = %room,
                "call-session task not spawned: no STT key (set DEEPGRAM_API_KEY for \
                 streaming STT, or XAI_API_KEY for batch STT)"
            );
            lease.await_room_finished();
            return;
        }

        // Mint a publish-capable join token for the server tap so the active
        // lane can also speak. The passive transcript lane only needs subscribe.
        let token_req = ocean_call::LiveKitTokenRequest {
            surface_id: ocean_call::room_tap::ROOM_TAP_IDENTITY.to_string(),
            participant_id: ocean_call::room_tap::ROOM_TAP_IDENTITY.to_string(),
            display_name: "Ocean".to_string(),
            can_publish: true,
            can_subscribe: true,
        };
        // This is an IN-PROCESS server lane (the daemon joining its own call room
        // to publish Ocean's TTS). It is entitled by construction — it never
        // crosses the HTTP trust boundary — so it explicitly asks for publish
        // (OCEAN-220). The wire authz gate lives on `room_livekit_token`.
        let token = match ocean_call::mint_join_token(
            &token_config,
            room,
            &token_req,
            ocean_call::PublishGrant::Allow,
        ) {
            Ok(t) => t.token,
            Err(e) => {
                tracing::warn!(room = %room, error = %e, "call-session token mint failed");
                lease.await_room_finished();
                return;
            }
        };
        let url = token_config.url.clone();

        // Persistence-enabled sink: a live call's transcript both streams onto the
        // SSE rail AND lands in a durable `call:<room>` room (OCEAN-170), so it
        // survives a daemon restart and is queryable after the call ends — same as
        // the demo path. `persist` keys off the orchestrator's `CallStarted.room_id`
        // and creates the room on the fly (an already-existing room is fine), so
        // this is safe whether or not the room was minted elsewhere first.
        // Counter-shared (OCEAN-255): any dropped transcript write folds into the
        // daemon-wide `persist_failures_total` reported at `GET /health`.
        let mut sink = BusSink::with_persistence_counter(
            state.events.clone(),
            state.rooms.clone(),
            state.persist_failures.clone(),
        );
        // The admission path already announced the start. Still let persist()
        // initialize the transcript from the orchestrator's start event.
        sink.suppress_started = true;
        let runner = DaemonTurnRunner::new(state.clone(), room.to_string());
        // The active lane speaks via xAI TTS (silence fallback if no key / xai-tts
        // off). Both STT modes share this — TTS is independent of the STT provider.
        let tts_key = xai_key.clone().unwrap_or_default();
        let session = CallSession::new(
            room.to_string(),
            Summarizer::new(SummaryPolicy::default()),
            // Wake active by default; an `OCEAN_CALL_MUTED=1` keeps a sensitive
            // call passive-only.
            WakeGate::new(call_voice_muted(), 2_000),
        );
        let room_owned = room.to_string();
        // Moved into the streaming arm of the spawned task (else unused there).
        let _ = &xai_key;

        tokio::spawn(async move {
            let _lease = lease;
            let (source, lk_room) = match LiveKitFrameSource::connect(&url, &token).await {
                Ok(pair) => pair,
                Err(e) => {
                    tracing::warn!(room = %room_owned, error = %e, "call tap connect failed");
                    // Close the lifecycle so no phantom in-progress call lingers.
                    state_emit_call_ended(&sink, &room_owned);
                    return;
                }
            };
            // Active-lane voice: real xAI TTS when built with `xai-tts`, else a
            // silence fallback (the publish path still runs and CallAgentSpoke
            // still fires). See ocean_call::tts_xai.
            let voice = LiveKitVoice::new(lk_room, default_tts_synth(&tts_key));
            let clock = || ocean_protocol::now_ms() as u64;

            // --- Streaming STT path (OCEAN-242): Deepgram live socket. ---
            #[cfg(feature = "deepgram-stt")]
            if use_streaming {
                use ocean_call::stt_deepgram::live::DeepgramStt;
                use ocean_call::stt_deepgram::DeepgramConfig;
                use ocean_call::{run_call_session_streaming, BargeInCanceller, BargeInVoice};
                use std::sync::Arc;

                // Safe: `use_streaming` is only true when `deepgram_key.is_some()`.
                let dg_key = deepgram_key.expect("deepgram key present when streaming");
                // Call lane audio is 16kHz mono; the provider must agree.
                let cfg = DeepgramConfig::default();
                let clock_arc: Arc<dyn Fn() -> u64 + Send + Sync> =
                    Arc::new(|| ocean_protocol::now_ms() as u64);
                // Call-start epoch so streaming segment timestamps are
                // call-relative, not wall-clock (OCEAN call-agent fix).
                let stream_started_ms = (clock_arc)();
                let (provider, events_rx) = match DeepgramStt::connect(
                    &cfg,
                    &dg_key,
                    clock_arc,
                    stream_started_ms,
                )
                .await
                {
                    Ok(pair) => pair,
                    Err(e) => {
                        tracing::warn!(room = %room_owned, error = %e, "deepgram connect failed");
                        // Close the lifecycle so no phantom in-progress call lingers.
                        state_emit_call_ended(&sink, &room_owned);
                        return;
                    }
                };
                tracing::info!(room = %room_owned, "call-session: streaming STT (deepgram) active");
                // Barge-in (OCEAN-243): a `BargeInCanceller` (the ActivitySink) and
                // a `BargeInVoice` wrapping the TTS share one signal. When Deepgram
                // raises `SpeechActivity::Onset` (the human started talking) the
                // canceller trips the signal, which cancels the in-flight
                // `voice.speak` — Ocean stops talking mid-utterance. A `Settled`
                // rearms it for the next answer. This is the one-line swap #173
                // designed for: `NoopActivitySink` → `BargeInCanceller`, plus the
                // voice wrap that makes its `speak` cancellable.
                let (canceller, signal) = BargeInCanceller::new();
                let voice = BargeInVoice::new(voice, signal);
                run_call_session_streaming(
                    session,
                    source,
                    Arc::new(provider),
                    events_rx,
                    runner,
                    voice,
                    sink,
                    canceller,
                    room_owned,
                    participants,
                    UtterancePolicy::default(),
                    clock,
                )
                .await;
                return;
            }

            // --- Batch STT path (default): verified xAI batch endpoint. ---
            // `xai_key` is guaranteed present here (the gate above returned early
            // when batch was selected without it).
            let xai_key = xai_key.expect("xai key present when batch STT selected");
            let transcriber = ocean_call::session_task::live::XaiTranscriber::new(xai_key);
            tracing::info!(room = %room_owned, "call-session: batch STT (xai) active");
            run_call_session(
                session,
                source,
                transcriber,
                runner,
                voice,
                sink,
                room_owned,
                participants,
                UtterancePolicy::default(),
                clock,
            )
            .await;
        });
    }
}

/// Emit a `CallEnded` for `room` through a [`super::BusSink`], so a failed live connect
/// still closes the call lifecycle (no phantom "in progress" call).
#[cfg(feature = "livekit-tap")]
fn state_emit_call_ended(sink: &BusSink, room: &str) {
    use ocean_call::EventSink;
    let mut sink = sink.clone();
    sink.emit(ocean_core::OceanEvent::CallEnded {
        call_id: room.to_string(),
        duration_ms: 0,
    });
}

/// Whether the call active lane is muted (passive-only). `OCEAN_CALL_MUTED=1`
/// (or `true`) keeps a sensitive call transcript-only — Ocean never speaks.
#[cfg(feature = "livekit-tap")]
fn call_voice_muted() -> bool {
    matches!(
        std::env::var("OCEAN_CALL_MUTED").ok().as_deref(),
        Some("1") | Some("true") | Some("TRUE")
    )
}

#[cfg(test)]
mod tests {
    use super::{call_room_token_allowed, webhook_action_to_event, DaemonTurnRunner};
    use crate::tests::{isolated_room_fixture_state, TestEnvRestore, AUTO_CONVENE_ENV_LOCK};
    use chrono::Utc;
    use ocean_call::{TurnRunner as _, WebhookAction};
    use ocean_core::{OceanEvent, RoomKey};
    use ocean_store::{RoomStore, SqliteRoomStore};

    /// The call lane writes the error into the log.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_call_turn_does_not_say_what_a_hook_printed() {
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _env = TestEnvRestore::capture(&[
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
        ]);
        let tmp = tempfile::tempdir().unwrap();
        let state = isolated_room_fixture_state(&tmp);
        let hook = |status| {
            format!(
                "[[hooks.UserPromptSubmit]]\ncommand = '/bin/sh'\n\
                 args = ['-c', 'echo canary >&2; exit {status}']\n"
            )
        };
        std::fs::write(tmp.path().join("ocean.toml"), hook(1) + &hook(2)).unwrap();
        let runtime = state.runtime.clone();
        let mut runner = DaemonTurnRunner::new(state, "call:example".into());
        let error = runner.run("hello").await.unwrap_err();
        assert_eq!(format!("{error:?}"), "agent turn failed: hook_blocked");

        // What was asked stays in the chat.
        let window = ocean_agent::SessionWindow {
            limit: Some(9),
            ..Default::default()
        };
        let chat = runtime.session_window(runner.session_id.unwrap(), window);
        let chat = chat.unwrap().expect("the chat of the call");
        assert_eq!(chat.transcript[0].text, "hello");
    }

    /// Nobody is on the line any more.
    #[tokio::test]
    async fn a_restart_does_not_continue_the_turn_of_a_call() {
        let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
        let _env = TestEnvRestore::capture(&[
            "OCEAN_AUTH_FILE",
            "OCEAN_CODEX_AUTH_FILE",
            "OCEAN_CONFIG_DIR",
            "OCEAN_MODEL",
            "OCEAN_YOLO",
        ]);
        let tmp = tempfile::tempdir().unwrap();
        let state = isolated_room_fixture_state(&tmp);
        let runtime = state.runtime.clone();
        let mut runner = DaemonTurnRunner::new(state, "call:example".into());
        runner.run("hello").await.unwrap();
        // As it was while it ran.
        let mut chat = runtime.session_write_for_test(runner.session_id.unwrap());
        chat.durable_turn.as_mut().unwrap().finished_ms = None;
        chat.last_turn_status = Some("running".into());
        runtime.save_session_for_test(chat);
        assert!(runtime.interrupt_unfinished_turns().is_empty());
        assert!(runtime.pending_continuations().is_empty());
    }

    #[test]
    fn webhook_join_call_starts_call_for_room() {
        let room = "call:example";
        let event = webhook_action_to_event(WebhookAction::JoinCall { room: room.into() });
        let Some(OceanEvent::CallStarted {
            call_id,
            room_id,
            participants,
        }) = event
        else {
            panic!("expected CallStarted for JoinCall");
        };
        assert_eq!(call_id, room);
        assert_eq!(room_id, room);
        assert!(participants.is_empty());
    }

    #[test]
    fn webhook_end_call_ends_call_with_zero_duration() {
        let room = "call:example";
        let event = webhook_action_to_event(WebhookAction::EndCall { room: room.into() });
        let Some(OceanEvent::CallEnded {
            call_id,
            duration_ms,
        }) = event
        else {
            panic!("expected CallEnded for EndCall");
        };
        assert_eq!(call_id, room);
        assert_eq!(duration_ms, 0);
    }

    #[test]
    fn webhook_ignore_emits_no_event() {
        assert!(webhook_action_to_event(WebhookAction::Ignore).is_none());
    }

    #[test]
    fn token_gate_allows_non_call_room_without_store_record() {
        let store = SqliteRoomStore::open_in_memory()
            .unwrap_or_else(|_| panic!("failed to open in-memory room store"));
        assert!(call_room_token_allowed(&store, "project:example"));
    }

    #[test]
    fn token_gate_allows_call_room_only_while_open() {
        let mut store = SqliteRoomStore::open_in_memory()
            .unwrap_or_else(|_| panic!("failed to open in-memory room store"));
        let room = "call:example";
        let key = RoomKey::new(room);
        assert!(!call_room_token_allowed(&store, room), "missing call room");

        store
            .create(key.clone(), "Example call", None, Utc::now())
            .unwrap_or_else(|_| panic!("failed to create call room fixture"));
        assert!(call_room_token_allowed(&store, room), "open call room");

        store
            .close(&key)
            .unwrap_or_else(|_| panic!("failed to close call room fixture"));
        assert!(!call_room_token_allowed(&store, room), "closed call room");
    }
}
