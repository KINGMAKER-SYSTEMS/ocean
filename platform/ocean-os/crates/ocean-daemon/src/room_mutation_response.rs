//! Connection-owned delivery fences for ordering-node mutation receipts.
//! Remote admission remains closed until every Room path has the same guarantee.
use std::convert::Infallible;

use axum::{
    extract::{ConnectInfo, Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use hyper::body::Bytes;
use ocean_core::RoomKey;
use ocean_store::AuthorityEnrollment;
use serde_json::Value;

use crate::{
    factory, persistent_rooms::with_rooms, room_permit::AuthorityPermit, room_replication,
    room_tls::RoomConnectionInfo, tailnet::PeerIdentity, AppState,
};

async fn acquire(
    state: &AppState,
    peer: &PeerIdentity,
    enrollment: &AuthorityEnrollment,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
    room: &RoomKey,
) -> Option<AuthorityPermit> {
    let Extension(ConnectInfo(connection)) = connection?;
    let certificate = connection.certificate?;
    let closer = connection.closer?;
    if certificate.as_bytes() != &enrollment.certificate_sha256
        || peer.node_key != enrollment.node_key
        || peer.user_id != enrollment.user_id
        || peer.member_id != enrollment.member_id
    {
        return None;
    }
    state
        .room_authority_fence
        .acquire_connection(enrollment.certificate_sha256, closer, || {
            with_rooms(state, |store| {
                store.ordering_live_authority(room, enrollment)
            })
            .unwrap_or(false)
        })
        .await
        .ok()
        .flatten()
}

fn protected(
    state: AppState,
    room: RoomKey,
    enrollment: AuthorityEnrollment,
    permit: AuthorityPermit,
    result: (StatusCode, Json<Value>),
) -> Response {
    let (status, Json(value)) = result;
    let Ok(bytes) = serde_json::to_vec(&value) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let source = tokio_stream::iter([Ok::<_, Infallible>(Bytes::from(bytes))]);
    let body = crate::room_permit::guarded_stream(source, permit, move || {
        with_rooms(&state, |store| {
            store.ordering_live_authority(&room, &enrollment)
        })
        .unwrap_or(false)
    });
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(axum::body::Body::from_stream(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub(crate) async fn submit(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    enrollment: Option<Extension<AuthorityEnrollment>>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
    Path(key): Path<String>,
    Json(req): Json<room_replication::Submission>,
) -> Response {
    let Some(Extension(enrollment)) = enrollment else {
        return room_replication::submit_authenticated(
            State(state),
            Extension(peer),
            None,
            Path(key),
            Json(req),
        )
        .await
        .into_response();
    };
    let room = RoomKey::new(&key);
    let Some(permit) = acquire(&state, &peer, &enrollment, connection, &room).await else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let result = room_replication::submit_authenticated(
        State(state.clone()),
        Extension(peer),
        Some(Extension(enrollment.clone())),
        Path(key),
        Json(req),
    )
    .await;
    protected(state, room, enrollment, permit, result)
}

pub(crate) async fn cancel(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    enrollment: Option<Extension<AuthorityEnrollment>>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
    Path(key): Path<String>,
    Json(req): Json<room_replication::Submission>,
) -> Response {
    let Some(Extension(enrollment)) = enrollment else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let room = RoomKey::new(&key);
    let Some(permit) = acquire(&state, &peer, &enrollment, connection, &room).await else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let result = room_replication::cancel_authenticated(
        State(state.clone()),
        Extension(peer),
        Some(Extension(enrollment.clone())),
        Path(key),
        Json(req),
    )
    .await;
    protected(state, room, enrollment, permit, result)
}

pub(crate) async fn work(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    enrollment: Option<Extension<AuthorityEnrollment>>,
    ConnectInfo(remote): ConnectInfo<std::net::SocketAddr>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
    Path(key): Path<String>,
    Json(req): Json<factory::Submission>,
) -> Response {
    let Some(Extension(enrollment)) = enrollment else {
        return factory::submit_authenticated(
            State(state),
            Extension(peer),
            None,
            ConnectInfo(remote),
            Path(key),
            Json(req),
        )
        .await
        .into_response();
    };
    let room = RoomKey::new(&key);
    let Some(permit) = acquire(&state, &peer, &enrollment, connection, &room).await else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let result = factory::submit_authenticated(
        State(state.clone()),
        Extension(peer),
        Some(Extension(enrollment.clone())),
        ConnectInfo(remote),
        Path(key),
        Json(req),
    )
    .await;
    protected(state, room, enrollment, permit, result)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ocean_core::{RoomParticipant, RoomParticipantKind};
    use ocean_store::RoomStore;
    use std::{sync::Arc, time::Duration};
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn revoked_after_handler_return_suppresses_each_mutation_receipt() {
        let (_tls_dir, _alice_tls, _owner_tls, alice_pin, _owner_pin) =
            crate::room_tls::tests::fixture();
        for kind in ["submit", "cancel", "work"] {
            let temp = tempfile::tempdir().unwrap();
            let state = crate::tests::fake_convene_state(&temp);
            let room = RoomKey::new("shared");
            let enrollment = {
                let mut store = state.rooms.lock().unwrap();
                store
                    .create(room.clone(), "Shared", None, chrono::Utc::now())
                    .unwrap();
                store
                    .add_participant(
                        &room,
                        RoomParticipant {
                            id: "alice".into(),
                            kind: RoomParticipantKind::Human,
                            display_name: "Alice".into(),
                        },
                        chrono::Utc::now(),
                    )
                    .unwrap();
                store
                    .configure_room_replication(&room, "nodekey:owner", true)
                    .unwrap();
                store
                    .authority_enroll(*alice_pin.as_bytes(), "nodekey:alice", 1, "alice")
                    .unwrap()
            };
            let peer = PeerIdentity {
                node_key: enrollment.node_key.clone(),
                user_id: 1,
                member_id: "alice".into(),
            };
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (socket, remote) = listener.accept().await.unwrap();
            let closer = Arc::new(crate::room_tls::ConnectionCloser::capture(&socket).unwrap());
            closer.activate().unwrap();
            let connection = Some(Extension(ConnectInfo(RoomConnectionInfo {
                remote,
                certificate: Some(alice_pin.clone()),
                closer: Some(closer.clone()),
            })));
            let message = serde_json::json!({"event_id": "ab".repeat(32), "body":"hello", "expected_member":"alice", "expected_user_id":1});
            let response = match kind {
                "submit" => submit(State(state.clone()), Extension(peer), Some(Extension(enrollment.clone())), connection, Path("shared".into()), Json(serde_json::from_value(message).unwrap())).await,
                "cancel" => cancel(State(state.clone()), Extension(peer), Some(Extension(enrollment.clone())), connection, Path("shared".into()), Json(serde_json::from_value(message).unwrap())).await,
                _ => work(State(state.clone()), Extension(peer), Some(Extension(enrollment.clone())), ConnectInfo(remote), connection, Path("shared".into()), Json(serde_json::from_value(serde_json::json!({"event_id":"cd".repeat(32),"job_id":"job1","body":"work","repo":"owner/repo","harness":"ocean","expected_member":"alice","expected_user_id":1})).unwrap())).await,
            };
            assert_eq!(response.status(), StatusCode::OK, "{kind}");
            state
                .rooms
                .lock()
                .unwrap()
                .authority_begin_revoke(&enrollment.certificate_sha256)
                .unwrap();
            let revoke_state = state.clone();
            let pin = enrollment.certificate_sha256;
            let mut revoke = tokio::spawn(async move {
                revoke_state
                    .room_authority_fence
                    .revoke(pin, || {
                        revoke_state.rooms.lock().unwrap().authority_revoke(&pin)?;
                        Ok(())
                    })
                    .await
            });
            let mut byte = [0];
            let _ = tokio::time::timeout(Duration::from_secs(1), client.read(&mut byte))
                .await
                .unwrap();
            assert!(tokio::time::timeout(Duration::from_millis(20), &mut revoke)
                .await
                .is_err());
            let body = axum::body::to_bytes(response.into_body(), 8192)
                .await
                .unwrap();
            assert!(
                body.is_empty(),
                "{kind} exposed a receipt after revocation began"
            );
            closer.finish();
            tokio::time::timeout(Duration::from_secs(1), revoke)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        }
    }
}
