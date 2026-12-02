//! Operator-only enrollment for connection-bound room certificates.
//!
//! These handlers belong only to the general loopback listener. They do not
//! open remote room access: every consumer must still enforce enrollment at
//! its commit or delivery boundary, including revocation of live streams.
use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::{header, StatusCode},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    persistent_rooms::with_rooms,
    room_agent_authority::{operator, ApiError, MapOnly},
    room_tls::CertificatePin,
    AppState,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EnrollRequest {
    certificate_sha256: String,
    node_key: String,
    user_id: u64,
    member_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RevokeRequest {
    certificate_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FactoryRuleRequest {
    room: String,
    repo: String,
    harness: String,
}

pub(super) async fn enroll(
    State(state): State<AppState>,
    request: Request,
) -> (StatusCode, Json<Value>) {
    if let Err(error) = operator(&state, request.headers()) {
        return error.response();
    }
    let Some(body) = read_body::<EnrollRequest>(request).await else {
        return ApiError::bad_request("invalid_request").response();
    };
    let Ok(pin) = CertificatePin::parse(&body.certificate_sha256) else {
        return ApiError::bad_request("invalid_certificate_pin").response();
    };
    let result = state
        .room_authority_fence
        .revoke(*pin.as_bytes(), || {
            Ok(with_rooms(&state, |store| {
                store.authority_enroll(
                    *pin.as_bytes(),
                    &body.node_key,
                    body.user_id,
                    &body.member_id,
                )
            }))
        })
        .await;
    match result {
        Ok(Ok(enrollment)) => (
            StatusCode::OK,
            Json(json!({"ok":true,"generation":enrollment.generation})),
        ),
        Ok(Err(ocean_store::RoomStoreError::Encode(_))) => {
            ApiError::conflict("invalid_or_conflicting_enrollment").response()
        }
        _ => ApiError::service_unavailable("room_authority_unavailable").response(),
    }
}

pub(super) async fn revoke(
    State(state): State<AppState>,
    request: Request,
) -> (StatusCode, Json<Value>) {
    if let Err(error) = operator(&state, request.headers()) {
        return error.response();
    }
    let Some(body) = read_body::<RevokeRequest>(request).await else {
        return ApiError::bad_request("invalid_request").response();
    };
    let Ok(pin) = CertificatePin::parse(&body.certificate_sha256) else {
        return ApiError::bad_request("invalid_certificate_pin").response();
    };
    if with_rooms(&state, |store| store.authority_begin_revoke(pin.as_bytes())).is_err() {
        return ApiError::service_unavailable("room_authority_unavailable").response();
    }
    let result = state
        .room_authority_fence
        .revoke(*pin.as_bytes(), || {
            Ok(with_rooms(&state, |store| {
                store.authority_revoke(pin.as_bytes())
            }))
        })
        .await;
    match result {
        Ok(Ok(revoked)) => (StatusCode::OK, Json(json!({"ok":true,"revoked":revoked}))),
        _ => ApiError::service_unavailable("room_authority_unavailable").response(),
    }
}

async fn read_body<T: serde::de::DeserializeOwned>(request: Request) -> Option<T> {
    let content_type = request.headers().get(header::CONTENT_TYPE)?.to_str().ok()?;
    if !content_type
        .split(';')
        .next()?
        .trim()
        .eq_ignore_ascii_case("application/json")
    {
        return None;
    }
    let bytes = to_bytes(request.into_body(), 4096).await.ok()?;
    let body: MapOnly<T> = serde_json::from_slice(&bytes).ok()?;
    Some(body.into_inner())
}

pub(super) async fn allow_factory_rule(
    State(state): State<AppState>,
    request: Request,
) -> (StatusCode, Json<Value>) {
    set_factory_rule(state, request, true).await
}

pub(super) async fn revoke_factory_rule(
    State(state): State<AppState>,
    request: Request,
) -> (StatusCode, Json<Value>) {
    set_factory_rule(state, request, false).await
}

async fn set_factory_rule(
    state: AppState,
    request: Request,
    allow: bool,
) -> (StatusCode, Json<Value>) {
    if let Err(error) = operator(&state, request.headers()) {
        return error.response();
    }
    let Some(body) = read_body::<FactoryRuleRequest>(request).await else {
        return ApiError::bad_request("invalid_request").response();
    };
    let room = ocean_core::RoomKey::new(&body.room);
    if !allow
        && with_rooms(&state, |store| {
            store.authority_begin_factory_rule_revoke(&room, &body.repo, &body.harness)
        })
        .is_err()
    {
        return ApiError::service_unavailable("room_authority_unavailable").response();
    }
    let result = state
        .room_authority_fence
        .revoke_all(|| {
            Ok(with_rooms(&state, |store| {
                store.authority_set_factory_rule(&room, &body.repo, &body.harness, allow)
            }))
        })
        .await;
    match result {
        Ok(Ok(changed)) => (
            StatusCode::OK,
            Json(json!({"ok": true, "changed": changed})),
        ),
        Ok(Err(ocean_store::RoomStoreError::Encode(_))) => {
            ApiError::bad_request("invalid_factory_rule").response()
        }
        Ok(Err(ocean_store::RoomStoreError::UnknownRoom(_))) => {
            ApiError::bad_request("unknown_room").response()
        }
        _ => ApiError::service_unavailable("room_authority_unavailable").response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, Bytes},
        http::Request,
        routing::put,
        Router,
    };
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use tower::ServiceExt;

    fn request(method: &str, credential: bool, body: &str) -> Request<Body> {
        let mut builder = Request::builder()
            .method(method)
            .uri("/v1/multiplayer/enrollments")
            .header("content-type", "application/json");
        if credential {
            builder = builder.header("x-ocean-operator", "test-room-operator");
        }
        builder.body(Body::from(body.to_owned())).unwrap()
    }

    #[tokio::test]
    async fn enrollment_requires_operator_and_revocation_is_durable() {
        let tmp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&tmp);
        let app = Router::new()
            .route("/v1/multiplayer/enrollments", put(enroll).delete(revoke))
            .with_state(state.clone());
        let pin = "ab".repeat(32);
        let body = json!({"certificate_sha256":pin,"node_key":"nodekey:one","user_id":1,"member_id":"alice"}).to_string();
        let denied = app
            .clone()
            .oneshot(request("PUT", false, &body))
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::SERVICE_UNAVAILABLE);
        let polled = Arc::new(AtomicBool::new(false));
        let marker = polled.clone();
        let unread = Body::from_stream(futures::stream::once(async move {
            marker.store(true, Ordering::SeqCst);
            Ok::<_, std::convert::Infallible>(Bytes::from_static(b"invalid"))
        }));
        let req = Request::builder()
            .method("PUT")
            .uri("/v1/multiplayer/enrollments")
            .header("content-type", "application/json")
            .body(unread)
            .unwrap();
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(!polled.load(Ordering::SeqCst));
        for (name, value) in [
            ("cookie", "session=fixture"),
            ("origin", "https://evil.example"),
        ] {
            let req = Request::builder()
                .method("PUT")
                .uri("/v1/multiplayer/enrollments")
                .header("content-type", "application/json")
                .header("x-ocean-operator", "test-room-operator")
                .header(name, value)
                .body(Body::from(body.clone()))
                .unwrap();
            assert_eq!(
                app.clone().oneshot(req).await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
        }
        assert_eq!(
            app.clone()
                .oneshot(request("PUT", true, &"x".repeat(4097)))
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert!(state
            .rooms
            .lock()
            .unwrap()
            .authority_lookup(&[0xab; 32])
            .unwrap()
            .is_none());
        assert_eq!(
            app.clone()
                .oneshot(request("PUT", true, &body))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let duplicate = format!("{{\"certificate_sha256\":\"{pin}\",\"node_key\":\"nodekey:one\",\"user_id\":1,\"user_id\":2,\"member_id\":\"alice\"}}");
        assert_eq!(
            app.clone()
                .oneshot(request("PUT", true, &duplicate))
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert!(state
            .rooms
            .lock()
            .unwrap()
            .authority_lookup(&[0xab; 32])
            .unwrap()
            .is_some());
        let revoke_body = json!({"certificate_sha256":pin}).to_string();
        assert_eq!(
            app.oneshot(request("DELETE", true, &revoke_body))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert!(state
            .rooms
            .lock()
            .unwrap()
            .authority_lookup(&[0xab; 32])
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn factory_policy_changes_require_operator_and_validate_input() {
        use ocean_store::RoomStore;
        let tmp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&tmp);
        let room = ocean_core::RoomKey::new("shared");
        state
            .rooms
            .lock()
            .unwrap()
            .create(room.clone(), "Shared", None, chrono::Utc::now())
            .unwrap();
        let app = Router::new()
            .route(
                "/v1/multiplayer/factory-rules",
                put(allow_factory_rule).delete(revoke_factory_rule),
            )
            .with_state(state.clone());
        let body = r#"{"room":"shared","repo":"owner/repo","harness":"ocean"}"#;
        let req = |method: &str, key: bool, value: &str| {
            let mut b = Request::builder()
                .method(method)
                .uri("/v1/multiplayer/factory-rules")
                .header("content-type", "application/json");
            if key {
                b = b.header("x-ocean-operator", "test-room-operator");
            }
            b.body(Body::from(value.to_owned())).unwrap()
        };
        assert_eq!(
            app.clone()
                .oneshot(req("PUT", false, body))
                .await
                .unwrap()
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(!state
            .rooms
            .lock()
            .unwrap()
            .authority_set_factory_rule(&room, "owner/repo", "ocean", false)
            .unwrap());
        assert_eq!(
            app.clone()
                .oneshot(req(
                    "PUT",
                    true,
                    r#"{"room":"shared","repo":"../evil","harness":"ocean"}"#
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            app.clone()
                .oneshot(req("PUT", true, body))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            app.oneshot(req("DELETE", true, body))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert!(!state
            .rooms
            .lock()
            .unwrap()
            .authority_set_factory_rule(&room, "owner/repo", "ocean", false)
            .unwrap());
    }

    #[tokio::test]
    async fn revocation_endpoint_cancels_and_drains_existing_permit_before_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&tmp);
        let pin = [0xab; 32];
        state
            .rooms
            .lock()
            .unwrap()
            .authority_enroll(pin, "nodekey:one", 1, "alice")
            .unwrap();
        let mut permit = state
            .room_authority_fence
            .acquire(pin, || {
                state
                    .rooms
                    .lock()
                    .unwrap()
                    .authority_lookup(&pin)
                    .unwrap()
                    .is_some()
            })
            .await
            .unwrap()
            .unwrap();
        let app = Router::new()
            .route("/v1/multiplayer/enrollments", put(enroll).delete(revoke))
            .with_state(state.clone());
        let body = json!({"certificate_sha256": "ab".repeat(32)}).to_string();
        let mut pending =
            tokio::spawn(async move { app.oneshot(request("DELETE", true, &body)).await.unwrap() });
        tokio::time::timeout(std::time::Duration::from_secs(1), permit.cancelled())
            .await
            .unwrap();
        assert!(state
            .rooms
            .lock()
            .unwrap()
            .authority_lookup(&pin)
            .unwrap()
            .is_none());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), &mut pending)
                .await
                .is_err()
        );
        drop(permit);
        let response = tokio::time::timeout(std::time::Duration::from_secs(1), pending)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(state
            .rooms
            .lock()
            .unwrap()
            .authority_lookup(&pin)
            .unwrap()
            .is_none());
    }
}
