//! LiveKit room tokens, call session leases and isolated voice turns.

use super::{
    build_prompt_control, emit_session_changed, with_rooms, AgentSessionId, AppState,
    CancellationToken, PermissionMode, PromptRequest, SessionId, Uuid,
};
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    Json,
};
use ocean_core::RoomKey;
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
pub(super) fn call_room_token_allowed(store: &ocean_store::SqliteRoomStore, room_id: &str) -> bool {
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
    let call_room_known = with_rooms(&state, |store| {
        call_room_token_allowed(store, room_id_trimmed)
    });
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
/// `res.stdout`, the full assistant text the runtime already streamed.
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
        .without_tools();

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
            .try_session_operation(session_id)
            .map_err(|_| anyhow::anyhow!("call session already has an active operation"))?;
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
        emit_session_changed(&self.state.agent_events, AgentSessionId(session_id));
        if res.ok {
            Ok(res.stdout)
        } else {
            anyhow::bail!("agent turn failed: {}", res.stderr)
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
