//! LiveKit room token authorization and HTTP handling.

use super::{with_rooms, AppState};
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    Json,
};
use ocean_core::RoomKey;
use serde_json::json;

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
