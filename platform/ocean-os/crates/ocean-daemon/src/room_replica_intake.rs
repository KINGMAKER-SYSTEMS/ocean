//! Replica message intake persists a non-authoritative exact intent. Only the
//! ordering node may accept it. Direct remote and scoped-loopback gates remain
//! closed until all room operations and client response lifetimes are fenced.
use std::sync::Arc;

use axum::{
    extract::{ConnectInfo, Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use hyper::body::Bytes;
use ocean_core::{RoomKey, RoomParticipantKind};
use ocean_store::AuthorityEnrollment;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    persistent_rooms::with_rooms_handle,
    room_replica_conduit::{bound_downstream, local_authority, replica_room},
    room_replication::TailnetHttpTransport,
    room_tls::{ConnectionCloser, RoomConnectionInfo},
    tailnet::PeerIdentity,
    AppState,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientIntent {
    #[serde(default)]
    author_id: String,
    #[serde(default)]
    author_kind: Option<RoomParticipantKind>,
    body: String,
    #[serde(default)]
    thread_parent_seq: Option<u64>,
    client_event_id: String,
}

/// Store one exact retryable message intent. This is not a room append, an
/// ordering-node admission, or a success receipt. Cancellation and network
/// uncertainty are resolved only against the ordering node's durable record.
async fn persist_intent(
    state: AppState,
    transport: TailnetHttpTransport,
    room: RoomKey,
    local: AuthorityEnrollment,
    closer: Arc<ConnectionCloser>,
    request: ClientIntent,
) -> Response {
    if request
        .author_kind
        .is_some_and(|kind| kind != RoomParticipantKind::Human)
        || (!request.author_id.is_empty() && request.author_id != local.member_id)
        || request.thread_parent_seq.is_some()
        || request.body.trim().is_empty()
        || request.body.len() > 65_536
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Some(tls) = &transport.tls else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if tls.tls.local_pin().as_bytes() != &local.certificate_sha256 {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let ordering = with_rooms_handle(&state.rooms, |store| {
        store.authority_lookup_node(&transport.ordering_node)
    });
    let Ok(Some(ordering)) = ordering else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let permit = state
        .room_authority_fence
        .acquire_stream(local.certificate_sha256, closer, || {
            local_authority(&state, &room, &local, &ordering)
        })
        .await;
    let Ok(Some(permit)) = permit else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let written = with_rooms_handle(&state.rooms, |store| {
        store.enqueue_replica_client_message_bound(
            &room,
            &local,
            &ordering,
            &request.client_event_id,
            &request.body,
        )
    });
    if written.is_err() {
        return StatusCode::CONFLICT.into_response();
    }
    let bytes = match serde_json::to_vec(
        &json!({"ok":true,"state":"pending","client_event_id":request.client_event_id}),
    ) {
        Ok(bytes) => bytes,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let source = tokio_stream::iter([Ok::<_, std::convert::Infallible>(Bytes::from(bytes))]);
    let body = crate::room_permit::guarded_stream(source, permit, move || {
        local_authority(&state, &room, &local, &ordering)
    });
    Response::builder()
        .status(StatusCode::ACCEPTED)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(axum::body::Body::from_stream(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Route legacy/ordering posts to their existing handler and replica requests
/// to a certificate-bound, non-authoritative durable intent. The outer room
/// guard still refuses both remote and scoped-loopback multiplayer callers.
pub(crate) async fn post_dispatch(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    enrollment: Option<Extension<AuthorityEnrollment>>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
    Path(raw_room): Path<String>,
    Json(value): Json<Value>,
) -> Response {
    let room = RoomKey::new(&raw_room);
    match replica_room(&state, &room) {
        Ok(false) => {
            if let Some(Extension(bound)) = enrollment {
                let Ok(request) = serde_json::from_value::<ClientIntent>(value) else {
                    return StatusCode::UNPROCESSABLE_ENTITY.into_response();
                };
                if request.client_event_id.len() != 64
                    || !request
                        .client_event_id
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    || request
                        .author_kind
                        .is_some_and(|kind| kind != RoomParticipantKind::Human)
                    || (!request.author_id.is_empty() && request.author_id != peer.member_id)
                    || request.thread_parent_seq.is_some()
                    || request.body.trim().is_empty()
                    || request.body.len() > 65_536
                {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                let payload = json!({"event_id":request.client_event_id,"body":request.body,"expected_member":peer.member_id,"expected_user_id":peer.user_id});
                let Ok(submission) =
                    serde_json::from_value::<crate::room_replication::Submission>(payload)
                else {
                    return StatusCode::BAD_REQUEST.into_response();
                };
                return crate::room_mutation_response::submit(
                    State(state),
                    Extension(peer),
                    Some(Extension(bound)),
                    connection,
                    Path(raw_room),
                    Json(submission),
                )
                .await;
            }
            let Ok(request) =
                serde_json::from_value::<crate::persistent_rooms::RoomMessageRequest>(value)
            else {
                return StatusCode::UNPROCESSABLE_ENTITY.into_response();
            };
            crate::tailnet::post_message(
                State(state),
                Extension(peer),
                None,
                Path(raw_room),
                Json(request),
            )
            .await
            .into_response()
        }
        Ok(true) => {
            if raw_room.is_empty() || raw_room.trim() != raw_room {
                return StatusCode::BAD_REQUEST.into_response();
            }
            let Some((local, closer)) =
                bound_downstream(Some(Extension(peer)), enrollment, connection)
            else {
                return StatusCode::UNAUTHORIZED.into_response();
            };
            let Ok(request) = serde_json::from_value::<ClientIntent>(value) else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            let transport = crate::room_replication::configured_client_transport(
                state.runtime.config_dir(),
                state.rooms.clone(),
                &room,
            );
            let Ok(transport) = transport else {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            };
            persist_intent(state, transport, room, local, closer, request).await
        }
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::room_replication::ReplicaTls;
    use http_body_util::BodyExt as _;
    use ocean_core::RoomParticipant;
    use ocean_store::RoomStore;

    #[tokio::test]
    async fn ordering_client_intake_requires_exact_id_and_queues_one_trigger() {
        let (_tls_dir, _alice_tls, _owner_tls, alice_pin, _owner_pin) =
            crate::room_tls::tests::fixture();
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let room = RoomKey::new("ordering");
        let enrollment = {
            let mut store = state.rooms.lock().unwrap();
            store
                .create(room.clone(), "Ordering", None, chrono::Utc::now())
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
            user_id: enrollment.user_id,
            member_id: enrollment.member_id.clone(),
        };
        let invoke = |value: serde_json::Value| {
            let state = state.clone();
            let peer = peer.clone();
            let enrollment = enrollment.clone();
            let pin = alice_pin.clone();
            async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let _client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
                    .await
                    .unwrap();
                let (socket, remote) = listener.accept().await.unwrap();
                let closer = Arc::new(ConnectionCloser::capture(&socket).unwrap());
                closer.activate().unwrap();
                let response = post_dispatch(
                    State(state),
                    Extension(peer),
                    Some(Extension(enrollment)),
                    Some(Extension(ConnectInfo(RoomConnectionInfo {
                        remote,
                        certificate: Some(pin),
                        closer: Some(closer.clone()),
                    }))),
                    Path("ordering".into()),
                    Json(value),
                )
                .await;
                let status = response.status();
                let bytes = response.into_body().collect().await.unwrap().to_bytes();
                closer.finish();
                (status, bytes)
            }
        };
        assert_eq!(
            invoke(json!({"body":"hello"})).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            invoke(json!({"body":"hello","client_event_id":"bad"}))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            invoke(json!({"body":"hello","client_event_id":"ab".repeat(32),"author_id":"other"}))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            invoke(json!({"body":"hello","client_event_id":"ab".repeat(32),"thread_parent_seq":1}))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        let body = json!({"body":"hello","client_event_id":"ab".repeat(32)});
        let first = invoke(body.clone()).await;
        let retry = invoke(body).await;
        assert_eq!(first.0, StatusCode::OK);
        assert_eq!(first, retry);
        assert_eq!(
            invoke(json!({"body":"changed","client_event_id":"ab".repeat(32)}))
                .await
                .0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            state
                .rooms
                .lock()
                .unwrap()
                .pending_ordering_message_triggers(&room, 10)
                .unwrap()
                .len(),
            1
        );
    }

    fn request(id: &str, body: &str) -> ClientIntent {
        ClientIntent {
            author_id: String::new(),
            author_kind: Some(RoomParticipantKind::Human),
            body: body.into(),
            thread_parent_seq: None,
            client_event_id: id.into(),
        }
    }

    #[tokio::test]
    async fn legacy_decode_and_replica_identity_remain_fail_closed() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let peer = PeerIdentity {
            node_key: "nodekey:bob".into(),
            user_id: 2,
            member_id: "bob".into(),
        };
        let invalid_legacy = post_dispatch(
            State(state.clone()),
            Extension(peer.clone()),
            None,
            None,
            Path("legacy".into()),
            Json(json!({"body":"hello","unexpected":true})),
        )
        .await;
        assert_eq!(invalid_legacy.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let room = RoomKey::new("replica");
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        state
            .rooms
            .lock()
            .unwrap()
            .provision_room_replica(
                &room,
                "Replica",
                "nodekey:owner",
                &[bob],
                chrono::Utc::now(),
            )
            .unwrap();
        let missing_certificate = post_dispatch(
            State(state.clone()),
            Extension(peer),
            None,
            None,
            Path("replica".into()),
            Json(json!({"body":"hello","client_event_id":"ab".repeat(32)})),
        )
        .await;
        assert_eq!(missing_certificate.status(), StatusCode::UNAUTHORIZED);
        assert!(state
            .rooms
            .lock()
            .unwrap()
            .pending_replica_messages(&room)
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn intent_is_pending_durable_exact_and_revocation_fenced() {
        let (_tls_dir, _owner_tls, local_tls, owner_pin, local_pin) =
            crate::room_tls::tests::fixture();
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let room = RoomKey::new("shared");
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let local = {
            let mut store = state.rooms.lock().unwrap();
            store
                .provision_room_replica(
                    &room,
                    "Shared",
                    "nodekey:owner",
                    &[bob],
                    chrono::Utc::now(),
                )
                .unwrap();
            store
                .authority_enroll(*owner_pin.as_bytes(), "nodekey:owner", 1, "alice")
                .unwrap();
            let local = store
                .authority_enroll(*local_pin.as_bytes(), "nodekey:bob", 2, "bob")
                .unwrap();
            let generation = store.begin_replica_import(&room).unwrap();
            assert!(store.finish_replica_import(&room, generation).unwrap());
            local
        };
        let inbound = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _client = tokio::net::TcpStream::connect(inbound.local_addr().unwrap())
            .await
            .unwrap();
        let (socket, _) = inbound.accept().await.unwrap();
        let closer = Arc::new(ConnectionCloser::capture(&socket).unwrap());
        let transport = || TailnetHttpTransport {
            address: "127.0.0.1:1".parse().unwrap(),
            ordering_node: "nodekey:owner".into(),
            provider: Arc::new(crate::tailnet::TailscaleLocalApi::from_config()),
            tls: Some(ReplicaTls {
                tls: local_tls.clone(),
                server_name: "ocean-room.test".into(),
                rooms: state.rooms.clone(),
            }),
        };
        let id = "ab".repeat(32);
        let response = persist_intent(
            state.clone(),
            transport(),
            room.clone(),
            local.clone(),
            closer.clone(),
            request(&id, "hello"),
        )
        .await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let payload: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(payload["state"], "pending");
        assert_eq!(payload["client_event_id"], id);
        let retry = persist_intent(
            state.clone(),
            transport(),
            room.clone(),
            local.clone(),
            closer.clone(),
            request(&id, "hello"),
        )
        .await;
        assert_eq!(retry.status(), StatusCode::ACCEPTED);
        drop(retry);
        let changed = persist_intent(
            state.clone(),
            transport(),
            room.clone(),
            local.clone(),
            closer.clone(),
            request(&id, "different"),
        )
        .await;
        assert_eq!(changed.status(), StatusCode::CONFLICT);
        assert_eq!(
            state
                .rooms
                .lock()
                .unwrap()
                .pending_replica_messages(&room)
                .unwrap()
                .len(),
            1
        );
        let waiting = persist_intent(
            state.clone(),
            transport(),
            room.clone(),
            local.clone(),
            closer.clone(),
            request(&"cd".repeat(32), "second"),
        )
        .await;
        assert_eq!(waiting.status(), StatusCode::ACCEPTED);
        state
            .rooms
            .lock()
            .unwrap()
            .authority_begin_revoke(local_pin.as_bytes())
            .unwrap();
        // A constructed but unpolled pending response must not emit once its
        // local certificate has entered the durable pending-deny state.
        assert!(waiting.into_body().frame().await.is_none());
        assert_eq!(
            persist_intent(
                state.clone(),
                transport(),
                room.clone(),
                local,
                closer,
                request(&"ef".repeat(32), "third")
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            state
                .rooms
                .lock()
                .unwrap()
                .pending_replica_messages(&room)
                .unwrap()
                .len(),
            2
        );
    }
}
