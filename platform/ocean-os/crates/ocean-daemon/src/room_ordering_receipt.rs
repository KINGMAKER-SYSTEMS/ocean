//! Certificate-bound ordering-node receipt reads. This route remains denied by
//! the outer Room gate until complete direct-peer admission is proven.
use std::convert::Infallible;

use axum::{
    extract::{ConnectInfo, Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Extension,
};
use hyper::body::Bytes;
use ocean_core::RoomKey;
use ocean_store::{AuthorityEnrollment, ReplicaClientStatus};
use serde_json::json;

use crate::{
    persistent_rooms::with_rooms, room_tls::RoomConnectionInfo, tailnet::PeerIdentity, AppState,
};

pub(crate) async fn get(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    enrollment: Option<Extension<AuthorityEnrollment>>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
    Path((raw_room, event)): Path<(String, String)>,
) -> Response {
    let (Some(Extension(enrollment)), Some(Extension(ConnectInfo(connection)))) =
        (enrollment, connection)
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let (Some(certificate), Some(closer)) = (connection.certificate, connection.closer) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if certificate.as_bytes() != &enrollment.certificate_sha256
        || peer.node_key != enrollment.node_key
        || peer.user_id != enrollment.user_id
        || peer.member_id != enrollment.member_id
        || raw_room.is_empty()
        || raw_room.trim() != raw_room
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let room = RoomKey::new(raw_room);
    let Ok(Some(permit)) = state
        .room_authority_fence
        .acquire_connection(enrollment.certificate_sha256, closer, || {
            with_rooms(&state, |store| {
                store.ordering_live_authority(&room, &enrollment)
            })
            .unwrap_or(false)
        })
        .await
    else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let receipt = match with_rooms(&state, |store| {
        store.ordering_client_message_status_bound(&room, &event, &enrollment)
    }) {
        Ok(receipt) => receipt,
        Err(_) => return StatusCode::FORBIDDEN.into_response(),
    };
    let (code, value) = match receipt {
        Some(receipt) => match receipt.status {
            ReplicaClientStatus::Accepted { message_seq } => (
                StatusCode::OK,
                json!({"ok":true,"client_event_id":event,"state":"accepted","message_seq":message_seq,"body_sha256":receipt.body_sha256}),
            ),
            ReplicaClientStatus::Rejected => (
                StatusCode::OK,
                json!({"ok":true,"client_event_id":event,"state":"rejected","body_sha256":receipt.body_sha256}),
            ),
            ReplicaClientStatus::Pending => {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        },
        None => (
            StatusCode::NOT_FOUND,
            json!({"ok":false,"error":"receipt_not_found"}),
        ),
    };
    let Ok(bytes) = serde_json::to_vec(&value) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let source = tokio_stream::iter([Ok::<_, Infallible>(Bytes::from(bytes))]);
    let protected = crate::room_permit::guarded_stream(source, permit, move || {
        with_rooms(&state, |store| {
            store.ordering_live_authority(&room, &enrollment)
        })
        .unwrap_or(false)
    });
    Response::builder()
        .status(code)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(axum::body::Body::from_stream(protected))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use axum::{routing::get as route_get, Router};
    use ocean_core::{RoomParticipant, RoomParticipantKind};
    use ocean_store::{OrderingRejection, ReplicationPending, RoomStore};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    #[tokio::test]
    async fn real_tls_receipts_bind_principal_body_and_revocation() {
        let (_tls_dir, alice_tls, owner_tls, alice_pin, owner_pin) =
            crate::room_tls::tests::fixture();
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let room = RoomKey::new("shared");
        let accepted_id = "ab".repeat(32);
        let cancelled_id = "cd".repeat(32);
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
            let enrollment = store
                .authority_enroll(*alice_pin.as_bytes(), "nodekey:alice", 1, "alice")
                .unwrap();
            store
                .submit_replicated_human_message_bound(
                    &room,
                    &enrollment.node_key,
                    &enrollment.member_id,
                    enrollment.user_id,
                    &accepted_id,
                    "hello",
                    chrono::Utc::now(),
                    &enrollment,
                )
                .unwrap();
            let item = ReplicationPending {
                event_id: cancelled_id.clone(),
                source_node: enrollment.node_key.clone(),
                author_id: enrollment.member_id.clone(),
                user_id: enrollment.user_id,
                body: "cancel me".into(),
            };
            assert_eq!(
                store
                    .cancel_ordering_message_bound(&room, &item, &enrollment)
                    .unwrap(),
                OrderingRejection::Rejected
            );
            enrollment
        };
        let peer = PeerIdentity {
            node_key: enrollment.node_key.clone(),
            user_id: enrollment.user_id,
            member_id: enrollment.member_id.clone(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let listener = crate::room_tls::RoomTlsListener::new(listener, owner_tls);
        let app = Router::new()
            .route(
                "/v1/rooms/persistent/{key}/replication/receipts/{client_event_id}",
                route_get(get),
            )
            .with_state(state.clone())
            .layer(Extension(enrollment))
            .layer(Extension(peer));
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<RoomConnectionInfo>(),
            )
            .await
            .unwrap();
        });
        let request = |id: String| {
            let alice_tls = &alice_tls;
            let owner_pin = &owner_pin;
            async move {
                let mut client = alice_tls
                    .connect(
                        TcpStream::connect(address).await.unwrap(),
                        "ocean-room.test".into(),
                        owner_pin,
                    )
                    .await
                    .unwrap();
                let raw = format!("GET /v1/rooms/persistent/shared/replication/receipts/{id} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
                client.write_all(raw.as_bytes()).await.unwrap();
                let mut response = Vec::new();
                tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    client.read_to_end(&mut response),
                )
                .await
                .unwrap()
                .unwrap();
                String::from_utf8(response).unwrap()
            }
        };
        let accepted = request(accepted_id.clone()).await;
        assert!(accepted.starts_with("HTTP/1.1 200"));
        assert!(accepted.contains("\"state\":\"accepted\""));
        assert!(
            accepted.contains("2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824")
        );
        let rejected = request(cancelled_id).await;
        assert!(rejected.contains("\"state\":\"rejected\""));
        state
            .rooms
            .lock()
            .unwrap()
            .authority_begin_revoke(alice_pin.as_bytes())
            .unwrap();
        assert!(request(accepted_id).await.starts_with("HTTP/1.1 403"));
        server.abort();
    }
}
