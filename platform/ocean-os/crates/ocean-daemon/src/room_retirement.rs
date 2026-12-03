//! Rooms S0 — retire a placeholder human into a real member.
//!
//! See `docs/specs/2026-09-09-ocean-rooms-participant-retirement.md`.
//!
//! `POST /v1/rooms/persistent/{key}/participants/{id}/retire
//!  {decision_id, successor_id}` — operator lane, replay-safe.
//!
//! The daemon, not the store, decides WHICH ids may be retired: only the two
//! placeholder shapes the old surface minted (`surface-operator`, and
//! `web-` followed by sixteen hex digits). Anything else — a real person, an
//! agent — is `participant_not_retirable`, whatever the operator asks. This is
//! the guard against the route becoming an identity-takeover primitive: the
//! only ids it can fold into someone are ids nobody was.

use axum::{
    extract::{Path, Request, State},
    http::StatusCode,
    Json,
};
use chrono::Utc;
use ocean_core::RoomKey;
use ocean_store::{RetireParticipantInput, RoomStoreError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::AppState;
use crate::persistent_rooms::{publish_room_wake, with_rooms};
use crate::room_agent_authority::{
    decision_digest, operator, validate_decision_id, validate_member_id, ApiError,
};

pub(super) const PLACEHOLDER_OPERATOR_ID: &str = "surface-operator";

/// Only the two placeholder shapes are retirable.
pub(super) fn is_retirable_placeholder(id: &str) -> bool {
    if id == PLACEHOLDER_OPERATOR_ID {
        return true;
    }
    let Some(hex) = id.strip_prefix("web-") else {
        return false;
    };
    hex.len() == 16
        && hex
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RetireBody {
    decision_id: String,
    successor_id: String,
}

#[derive(Serialize)]
struct RetireDigestInput<'a> {
    room_id: &'a str,
    from_id: &'a str,
    successor_id: &'a str,
}

pub(super) struct AliasProjection {
    pub(super) aliases: Value,
    pub(super) truncated: bool,
}

pub(super) fn aliases_projection(
    store: &mut ocean_store::SqliteRoomStore,
    room: &RoomKey,
) -> Result<AliasProjection, RoomStoreError> {
    let page = store.room_participant_aliases(room)?;
    Ok(AliasProjection {
        aliases: json!(page
            .aliases
            .iter()
            .map(|a| json!({ "from": a.from_id, "to": a.to_id, "retired_at": a.retired_at }))
            .collect::<Vec<_>>()),
        truncated: page.has_more,
    })
}

pub(super) async fn room_participant_retire(
    State(state): State<AppState>,
    Path((key, participant_id)): Path<(String, String)>,
    request: Request,
) -> (StatusCode, Json<Value>) {
    let principal = match operator(&state, request.headers()) {
        Ok(value) => value,
        Err(error) => return error.response(),
    };
    let Some(body) = crate::room_enrollment::read_body::<RetireBody>(request).await else {
        return ApiError::bad_request("invalid_request").response();
    };
    retire_checked(state, key, participant_id, principal, body).await
}

async fn retire_checked(
    state: AppState,
    key: String,
    participant_id: String,
    principal: crate::room_operator::OperatorPrincipal,
    body: RetireBody,
) -> (StatusCode, Json<Value>) {
    let prepare = (|| -> Result<(RoomKey, RetireParticipantInput), ApiError> {
        let room = RoomKey::new(key.trim());
        if room.as_str().is_empty() {
            return Err(ApiError::bad_request("invalid_room_key"));
        }
        let from_id = participant_id.trim().to_string();
        if !is_retirable_placeholder(&from_id) {
            return Err(ApiError::bad_request("participant_not_retirable"));
        }
        let successor_id = validate_member_id(&body.successor_id, "invalid_successor_id")?;
        if successor_id.is_empty()
            || successor_id == from_id
            || is_retirable_placeholder(&successor_id)
        {
            return Err(ApiError::bad_request("invalid_successor_id"));
        }
        let decision_id = validate_decision_id(&body.decision_id)?;
        let digest = decision_digest(&RetireDigestInput {
            room_id: room.as_str(),
            from_id: &from_id,
            successor_id: &successor_id,
        })?;
        Ok((
            room,
            RetireParticipantInput {
                from_id,
                successor_id,
                actor: principal.id().to_string(),
                decision_id,
                request_digest: digest,
            },
        ))
    })();
    let (room, input) = match prepare {
        Ok(value) => value,
        Err(error) => return error.response(),
    };
    if let Err(error) = with_rooms(&state, |store| {
        store.begin_participant_retirement(&room, &input)
    }) {
        return retirement_error(error, &input.from_id).response();
    }
    let outcome = state
        .room_authority_fence
        .revoke_all(|| {
            Ok(with_rooms(&state, |store| {
                store.retire_participant(&room, input.clone(), Utc::now())
            }))
        })
        .await;
    let outcome = match outcome {
        Ok(value) => value,
        Err(_) => return ApiError::service_unavailable("room_authority_unavailable").response(),
    };
    let (retired, changed, audit) = match outcome {
        Ok(value) => value,
        Err(error) => return retirement_error(error, &input.from_id).response(),
    };
    let result = (|| -> Result<(StatusCode, Value), ApiError> {
        if let Some(audit) = audit.as_ref() {
            publish_room_wake(&state, &room, audit);
        }
        let (owner, alias_projection) = with_rooms(&state, |store| {
            let owner = store.local_room_owner(&room)?.map(|o| o.member_id);
            let aliases = aliases_projection(store, &room)?;
            Ok::<_, RoomStoreError>((owner, aliases))
        })
        .map_err(ApiError::from)?;
        Ok((
            StatusCode::OK,
            json!({
                "ok": true,
                "changed": changed,
                "alias": { "from": retired.from_id, "to": retired.to_id },
                "owner_moved": retired.owner_moved,
                "agents_moved": retired.agents_moved.to_string(),
                "owner_member_id": owner,
                "aliases": alias_projection.aliases,
                "aliases_truncated": alias_projection.truncated,
            }),
        ))
    })();
    match result {
        Ok((status, body)) => (status, Json(body)),
        Err(error) => error.response(),
    }
}

fn retirement_error(error: RoomStoreError, from_id: &str) -> ApiError {
    match error {
        RoomStoreError::UnknownParticipant { participant, .. } if participant == from_id => {
            ApiError::not_found("participant_not_found")
        }
        RoomStoreError::UnknownParticipant { .. } => ApiError::conflict("successor_not_human"),
        RoomStoreError::ParticipantKindConflict { participant, .. } if participant == from_id => {
            ApiError::bad_request("participant_not_retirable")
        }
        RoomStoreError::ParticipantKindConflict { .. } => ApiError::conflict("successor_not_human"),
        error => ApiError::from(error),
    }
}

/// Local operator recovery may finish only the exact already-reserved or
/// completed retirement; this route cannot initiate an unrelated retirement.
pub(super) async fn recover_pending_retirement(
    State(state): State<AppState>,
    Path((key, participant_id)): Path<(String, String)>,
    request: Request,
) -> (StatusCode, Json<Value>) {
    let principal = match operator(&state, request.headers()) {
        Ok(value) => value,
        Err(error) => return error.response(),
    };
    let Some(body) = crate::room_enrollment::read_body::<RetireBody>(request).await else {
        return ApiError::bad_request("invalid_request").response();
    };
    let room = RoomKey::new(key.trim());
    let from_id = participant_id.trim().to_owned();
    if room.as_str().is_empty() || !is_retirable_placeholder(&from_id) {
        return ApiError::bad_request("participant_not_retirable").response();
    }
    let successor_id = match validate_member_id(&body.successor_id, "invalid_successor_id") {
        Ok(value) => value,
        Err(error) => return error.response(),
    };
    let decision_id = match validate_decision_id(&body.decision_id) {
        Ok(value) => value,
        Err(error) => return error.response(),
    };
    let digest = match decision_digest(&RetireDigestInput {
        room_id: room.as_str(),
        from_id: &from_id,
        successor_id: &successor_id,
    }) {
        Ok(value) => value,
        Err(error) => return error.response(),
    };
    let input = RetireParticipantInput {
        from_id,
        successor_id,
        actor: principal.id().to_owned(),
        decision_id,
        request_digest: digest,
    };
    match with_rooms(&state, |store| {
        store.retirement_recovery_matches(&room, &input)
    }) {
        Ok(true) => retire_checked(state, key, participant_id, principal, body).await,
        Ok(false) => ApiError::conflict("retirement_not_pending").response(),
        Err(error) => ApiError::from(error).response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn recovery_requires_exact_receipt_and_drains_permits() {
        use axum::{body::Body, http::Request, routing::post, Router};
        use ocean_core::{RoomParticipant, RoomParticipantKind};
        use ocean_store::RoomStore;
        use tower::ServiceExt;
        let tmp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&tmp);
        let room = RoomKey::new("shared");
        {
            let mut store = state.rooms.lock().unwrap();
            store
                .create(room.clone(), "Shared", None, Utc::now())
                .unwrap();
            for id in ["surface-operator", "alice"] {
                store
                    .add_participant(
                        &room,
                        RoomParticipant {
                            id: id.into(),
                            display_name: id.into(),
                            kind: RoomParticipantKind::Human,
                        },
                        Utc::now(),
                    )
                    .unwrap();
            }
        }
        let app = Router::new()
            .route(
                "/v1/multiplayer/rooms/{key}/participants/{id}/retire",
                post(recover_pending_retirement),
            )
            .with_state(state.clone());
        let request = |operator: bool| {
            let mut builder = Request::builder()
                .method("POST")
                .uri("/v1/multiplayer/rooms/shared/participants/surface-operator/retire")
                .header("content-type", "application/json");
            if operator {
                builder = builder.header("x-ocean-operator", "test-room-operator");
            }
            builder
                .body(Body::from(
                    r#"{"decision_id":"11111111-1111-4111-8111-111111111111","successor_id":"alice"}"#,
                ))
                .unwrap()
        };
        assert_eq!(
            app.clone().oneshot(request(false)).await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            app.clone().oneshot(request(true)).await.unwrap().status(),
            StatusCode::CONFLICT
        );
        let mut permit = state
            .room_authority_fence
            .acquire([1; 32], || true)
            .await
            .unwrap()
            .unwrap();
        let digest = decision_digest(&RetireDigestInput {
            room_id: "shared",
            from_id: "surface-operator",
            successor_id: "alice",
        })
        .unwrap();
        let input = RetireParticipantInput {
            from_id: "surface-operator".into(),
            successor_id: "alice".into(),
            actor: "operator:test".into(),
            decision_id: "11111111-1111-4111-8111-111111111111".into(),
            request_digest: digest,
        };
        state
            .rooms
            .lock()
            .unwrap()
            .begin_participant_retirement(&room, &input)
            .unwrap();
        let mut pending =
            tokio::spawn(async move { app.clone().oneshot(request(true)).await.unwrap() });
        tokio::time::timeout(std::time::Duration::from_secs(1), permit.cancelled())
            .await
            .unwrap();
        assert!(!state
            .rooms
            .lock()
            .unwrap()
            .authority_room_member(&room, "surface-operator")
            .unwrap());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), &mut pending)
                .await
                .is_err()
        );
        drop(permit);
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(1), pending)
                .await
                .unwrap()
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }

    #[test]
    fn only_the_two_placeholder_shapes_are_retirable() {
        assert!(is_retirable_placeholder("surface-operator"));
        assert!(is_retirable_placeholder("web-18c11f5d551e63f8"));
        for not in [
            "smaths",
            "ecfromthedc",
            "room-builder",
            "web-",
            "web-18c11f5d551e63f",
            "web-18c11f5d551e63f8a",
            "web-18C11F5D551E63F8",
            "web-zz11f5d551e63f8x",
            "Operator",
            "",
        ] {
            assert!(!is_retirable_placeholder(not), "{not}");
        }
    }
}
