//! Narrow direct-mTLS acknowledgement of a replica delivery drain.
//!
//! The release handler deliberately does not use the normal current-enrollment lookup:
//! a pending revoke hides that lookup, yet the same certificate must be able
//! to release its exact outstanding reservation. No middleware currently
//! exposes this route. The verified leaf pin comes from the accepted TLS
//! connection, never a header or address lookup.
use crate::{
    persistent_rooms::with_rooms, room_tls::RoomConnectionInfo, tailnet::PeerIdentity, AppState,
};
use axum::{
    extract::{ConnectInfo, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Extension, Json,
};
use ocean_core::RoomKey;
use ocean_store::AuthorityEnrollment;
use serde::Deserialize;

struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);
impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Reserve a previously persisted replica obligation at the live ordering
/// node. Any error leaves the local outbox intact: a request may have committed
/// even when its response is lost, and must be resolved by exact release.
#[allow(dead_code)]
pub(crate) async fn reserve_over_tls(
    transport: &crate::room_replication::TailnetHttpTransport,
    item: &ocean_store::PendingReplicaDelivery,
) -> anyhow::Result<()> {
    use anyhow::{ensure, Context};
    use http_body_util::Full;
    use hyper::body::Bytes;
    let tls = transport.tls.as_ref().context("ordering TLS unavailable")?;
    ensure!(
        transport.ordering_node == item.ordering_node,
        "ordering node changed"
    );
    ensure!(
        tls.tls.local_pin().as_bytes() == &item.local_certificate,
        "local certificate changed"
    );
    ensure!(
        crate::persistent_rooms::with_rooms_handle(&tls.rooms, |store| {
            let local = store.authority_lookup(&item.local_certificate)?;
            let ordering = store.authority_lookup(&item.ordering_certificate)?;
            let valid = match (local, ordering) {
                (Some(local), Some(ordering)) => {
                    local.generation == item.local_generation
                        && local.member_id == item.member_id
                        && ordering.node_key == item.ordering_node
                        && ordering.generation == item.ordering_generation
                        && store.replica_live_authority(&item.room, &ordering, &local)?
                }
                _ => false,
            };
            Ok::<bool, ocean_store::RoomStoreError>(
                store.has_multiplayer_exclusive_ownership()
                    && store.pending_replica_deliveries()?.contains(item)
                    && valid,
            )
        })?,
        "replica delivery obligation unavailable"
    );
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let (stream, ordering) = transport.connect_live_tls().await?;
        ensure!(
            ordering.node_key == item.ordering_node
                && ordering.certificate_sha256 == item.ordering_certificate
                && ordering.generation == item.ordering_generation,
            "ordering enrollment changed"
        );
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream)).await?;
        let _driver = AbortOnDrop(tokio::spawn(async move {
            let _ = connection.await;
        }));
        let mut url = reqwest::Url::parse(&format!("http://{}/", transport.address))?;
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid ordering address"))?
            .extend([
                "v1",
                "rooms",
                "persistent",
                item.room.as_str(),
                "replication",
                "delivery-reserve",
            ]);
        let body = serde_json::to_vec(&serde_json::json!({"token": item.token}))?;
        let request = hyper::Request::builder()
            .method(hyper::Method::POST)
            .uri(url.path())
            .header(axum::http::header::HOST, transport.address.to_string())
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .header(axum::http::header::CONNECTION, "close")
            .body(Full::new(Bytes::from(body)))?;
        let response = sender.send_request(request).await?;
        ensure!(
            response.status() == StatusCode::NO_CONTENT,
            "ordering reservation was not acknowledged"
        );
        Ok(())
    })
    .await
    .context("ordering reservation timed out")?
}

/// Send only a release over a new direct connection pinned to the ordering
/// certificate recorded before delivery. Current enrollment is intentionally
/// not required: pending revocation must not strand the release. The caller
/// must first prove that every protected downstream socket has stopped; this
/// function does not provide that proof or settle the local outbox itself.
async fn release_over_tls(
    transport: &crate::room_replication::TailnetHttpTransport,
    item: &ocean_store::PendingReplicaDelivery,
) -> anyhow::Result<()> {
    use anyhow::{ensure, Context};
    use http_body_util::Full;
    use hyper::body::Bytes;
    use std::time::Duration;

    let address = transport.address;
    let tailnet = match address.ip() {
        std::net::IpAddr::V4(ip) => {
            let octets = ip.octets();
            octets[0] == 100 && (64..=127).contains(&octets[1])
        }
        std::net::IpAddr::V6(ip) => {
            let segments = ip.segments();
            segments[0] == 0xfd7a && segments[1] == 0x115c && segments[2] == 0xa1e0
        }
    };
    ensure!(
        address.port() != 0 && (tailnet || (cfg!(test) && address.ip().is_loopback())),
        "invalid ordering address"
    );
    ensure!(
        transport.ordering_node == item.ordering_node,
        "ordering node changed"
    );
    let tls = transport.tls.as_ref().context("ordering TLS unavailable")?;
    ensure!(
        tls.tls.local_pin().as_bytes() == &item.local_certificate,
        "local certificate changed"
    );
    let pin_hex: String = item
        .ordering_certificate
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let pin = crate::room_tls::CertificatePin::parse(&pin_hex)?;
    tokio::time::timeout(Duration::from_secs(10), async {
        let socket = tokio::net::TcpStream::connect(address).await?;
        ensure!(socket.peer_addr()? == address, "ordering address changed");
        let stream = tls
            .tls
            .connect(socket, tls.server_name.clone(), &pin)
            .await?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream)).await?;
        let _driver = AbortOnDrop(tokio::spawn(async move {
            let _ = connection.await;
        }));
        let mut url = reqwest::Url::parse(&format!("http://{address}/"))?;
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid ordering address"))?
            .extend([
                "v1",
                "rooms",
                "persistent",
                item.room.as_str(),
                "replication",
                "delivery-release",
            ]);
        let body = serde_json::to_vec(&serde_json::json!({"token": item.token}))?;
        let request = hyper::Request::builder()
            .method(hyper::Method::POST)
            .uri(url.path())
            .header(axum::http::header::HOST, address.to_string())
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .header(axum::http::header::CONNECTION, "close")
            .body(Full::new(Bytes::from(body)))?;
        let result = sender.send_request(request).await;
        let response = result?;
        ensure!(
            response.status() == StatusCode::NO_CONTENT,
            "ordering release was not acknowledged"
        );
        Ok(())
    })
    .await
    .context("ordering release timed out")?
}

/// Recovery runs before any room tasks or listeners start, while this process
/// exclusively owns the multiplayer database. Thus no connection from the
/// previous process can still be producing protected output. If the old TLS
/// credential, pinned ordering peer, or acknowledgement is unavailable, keep
/// the obligation and fail startup rather than guessing that it was released.
pub(crate) async fn recover_before_listening(state: &AppState) -> anyhow::Result<()> {
    use anyhow::ensure;
    let pending = with_rooms(state, |store| store.pending_replica_deliveries())?;
    if pending.is_empty() {
        return Ok(());
    }
    ensure!(
        with_rooms(state, |store| Ok::<bool, ocean_store::RoomStoreError>(
            store.has_multiplayer_exclusive_ownership()
        ))?,
        "replica recovery requires exclusive multiplayer store ownership"
    );
    for item in pending {
        let transport = crate::room_replication::configured_client_transport(
            state.runtime.config_dir(),
            state.rooms.clone(),
            &item.room,
        )?;
        release_over_tls(&transport, &item).await?;
        ensure!(
            with_rooms(state, |store| store.finish_replica_delivery(&item))?,
            "replica recovery obligation changed"
        );
    }
    Ok(())
}

/// Settle a live obligation only after its exact downstream TLS transport has
/// finished. This is not wired to client reads: those also need an ordering
/// protocol that binds each response to the same reservation token and blocks
/// release while any corresponding upstream response remains active.
#[allow(dead_code)]
pub(crate) async fn settle_after_downstream(
    state: &AppState,
    transport: &crate::room_replication::TailnetHttpTransport,
    item: &ocean_store::PendingReplicaDelivery,
    downstream: &RoomConnectionInfo,
) -> anyhow::Result<()> {
    use anyhow::ensure;
    ensure!(
        downstream
            .certificate
            .as_ref()
            .is_some_and(|pin| pin.as_bytes() == &item.local_certificate),
        "downstream certificate changed"
    );
    let closer = downstream
        .closer
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("downstream TLS connection unavailable"))?;
    let eligible = with_rooms(state, |store| {
        Ok::<bool, ocean_store::RoomStoreError>(
            store.has_multiplayer_exclusive_ownership()
                && store.pending_replica_deliveries()?.contains(item),
        )
    })?;
    ensure!(eligible, "replica delivery obligation unavailable");
    closer.wait_finished().await?;
    release_over_tls(transport, item).await?;
    ensure!(
        with_rooms(state, |store| store.finish_replica_delivery(item))?,
        "replica delivery obligation changed"
    );
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReleaseRequest {
    token: String,
}

/// Reserve a single ordering-side delivery obligation before any response
/// bytes are authorized. A lost response leaves the durable reservation in
/// place; it is never automatically interpreted as a release.
pub(crate) async fn reserve(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    enrollment: Option<Extension<AuthorityEnrollment>>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
    Path(raw_room): Path<String>,
    Json(request): Json<ReleaseRequest>,
) -> Response {
    let (Some(Extension(enrollment)), Some(Extension(ConnectInfo(connection)))) =
        (enrollment, connection)
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let (Some(certificate), Some(closer)) = (connection.certificate, connection.closer) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if raw_room.is_empty()
        || raw_room.trim() != raw_room
        || certificate.as_bytes() != &enrollment.certificate_sha256
        || peer.node_key != enrollment.node_key
        || peer.user_id != enrollment.user_id
        || peer.member_id != enrollment.member_id
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let room = RoomKey::new(raw_room);
    let Ok(Some(_permit)) = state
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
    match with_rooms(&state, |store| {
        store.reserve_ordering_delivery(&room, &request.token, &enrollment)
    }) {
        Ok(()) => Response::builder()
            .status(StatusCode::NO_CONTENT)
            .header(axum::http::header::CONNECTION, "close")
            .body(axum::body::Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(_) => StatusCode::CONFLICT.into_response(),
    }
}

/// Release or tombstone only a reservation for the exact verified TLS leaf.
/// The acknowledgement is a cooperative replica assertion, not attestation
/// that a malicious peer actually stopped sending buffered bytes.
pub(crate) async fn release(
    State(state): State<AppState>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
    Path(raw_room): Path<String>,
    Json(request): Json<ReleaseRequest>,
) -> Response {
    let Some(Extension(ConnectInfo(connection))) = connection else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let (Some(certificate), Some(_closer)) = (connection.certificate, connection.closer) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if raw_room.is_empty() || raw_room.trim() != raw_room {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let room = RoomKey::new(raw_room);
    let pin = *certificate.as_bytes();
    let exclusive = with_rooms(&state, |store| {
        Ok::<bool, ocean_store::RoomStoreError>(store.has_multiplayer_exclusive_ownership())
    })
    .unwrap_or(false);
    if !exclusive {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    // This deliberately cancels *all* active connections for the certificate,
    // not just this token. Admission stays locked until every connection-owned
    // guard has drained and the durable release commits.
    let result = state
        .room_authority_fence
        .revoke(pin, || {
            with_rooms(&state, |store| {
                store.release_ordering_delivery(&room, &request.token, &pin)
            })
            .map_err(anyhow::Error::from)
        })
        .await;
    match result {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

/// Acquire a socket-lifetime read guard only for a current, exact delivery
/// reservation. Its caller must retain this guard through protected output.
/// The release handler drains this certificate's guards before committing.
/// No production endpoint uses this unreviewed protocol yet.
#[allow(dead_code)]
async fn acquire_delivery_guard(
    state: &AppState,
    peer: &PeerIdentity,
    enrollment: &AuthorityEnrollment,
    connection: &RoomConnectionInfo,
    room: &RoomKey,
    token: &str,
) -> Option<crate::room_permit::AuthorityPermit> {
    let certificate = connection.certificate.as_ref()?;
    let closer = connection.closer.clone()?;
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
                Ok::<bool, ocean_store::RoomStoreError>(
                    store.has_multiplayer_exclusive_ownership()
                        && store.ordering_live_authority(room, enrollment)?
                        && store.ordering_delivery_active(room, token, enrollment)?,
                )
            })
            .unwrap_or(false)
        })
        .await
        .ok()
        .flatten()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeliveryTranscriptRequest {
    token: String,
    #[serde(default)]
    after_seq: Option<u64>,
}

/// Ordering-side transcript with an additional reservation guard attached to
/// this same accepted socket. The route is intentionally not registered until
/// the replica conduit and pending-revocation release admission are reviewed.
#[allow(dead_code)]
pub(crate) async fn delivery_transcript(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    enrollment: Option<Extension<AuthorityEnrollment>>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
    Path(raw_room): Path<String>,
    Json(request): Json<DeliveryTranscriptRequest>,
) -> Response {
    let (Some(Extension(enrollment)), Some(Extension(ConnectInfo(connection)))) =
        (enrollment, connection)
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let room = RoomKey::new(&raw_room);
    let Some(_guard) = acquire_delivery_guard(
        &state,
        &peer,
        &enrollment,
        &connection,
        &room,
        &request.token,
    )
    .await
    else {
        return StatusCode::FORBIDDEN.into_response();
    };
    crate::room_replication::transcript_authenticated(
        State(state),
        Extension(peer),
        Some(Extension(enrollment)),
        Some(Extension(ConnectInfo(connection))),
        Path(raw_room),
        axum::extract::Query(crate::room_replication::Page {
            after_seq: request.after_seq,
        }),
    )
    .await
}

/// Reservation-bound message stream. Neither this nor the receipt wrapper is
/// registered on the production room listener yet.
#[allow(dead_code)]
pub(crate) async fn delivery_events(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    enrollment: Option<Extension<AuthorityEnrollment>>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
    Path(raw_room): Path<String>,
    Json(request): Json<DeliveryTranscriptRequest>,
) -> Response {
    let (Some(Extension(enrollment)), Some(Extension(ConnectInfo(connection)))) =
        (enrollment, connection)
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let room = RoomKey::new(&raw_room);
    let Some(_guard) = acquire_delivery_guard(
        &state,
        &peer,
        &enrollment,
        &connection,
        &room,
        &request.token,
    )
    .await
    else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Ok(query) = serde_json::from_value::<crate::persistent_rooms::RoomEventsQuery>(
        serde_json::json!({"after_seq": request.after_seq}),
    ) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    crate::room_ordering_sse::events(
        State(state),
        Path(raw_room),
        axum::extract::Query(query),
        axum::http::HeaderMap::new(),
        Some(Extension(enrollment)),
        Some(Extension(ConnectInfo(connection))),
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeliveryReceiptRequest {
    token: String,
    event_id: String,
}

#[allow(dead_code)]
pub(crate) async fn delivery_receipt(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    enrollment: Option<Extension<AuthorityEnrollment>>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
    Path(raw_room): Path<String>,
    Json(request): Json<DeliveryReceiptRequest>,
) -> Response {
    let (Some(Extension(enrollment)), Some(Extension(ConnectInfo(connection)))) =
        (enrollment, connection)
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let room = RoomKey::new(&raw_room);
    let Some(_guard) = acquire_delivery_guard(
        &state,
        &peer,
        &enrollment,
        &connection,
        &room,
        &request.token,
    )
    .await
    else {
        return StatusCode::FORBIDDEN.into_response();
    };
    crate::room_ordering_receipt::get(
        State(state),
        Extension(peer),
        Some(Extension(enrollment)),
        Some(Extension(ConnectInfo(connection))),
        Path((raw_room, request.event_id)),
    )
    .await
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use axum::{routing::post, Router};
    use ocean_core::{RoomParticipant, RoomParticipantKind};
    use ocean_store::{RoomStore, SqliteRoomStore};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    async fn token_test_read(
        State(state): State<AppState>,
        Extension(peer): Extension<PeerIdentity>,
        Extension(enrollment): Extension<AuthorityEnrollment>,
        ConnectInfo(connection): ConnectInfo<RoomConnectionInfo>,
        Path(raw_room): Path<String>,
        Json(request): Json<ReleaseRequest>,
    ) -> Response {
        let Some(permit) = acquire_delivery_guard(
            &state,
            &peer,
            &enrollment,
            &connection,
            &RoomKey::new(raw_room),
            &request.token,
        )
        .await
        else {
            return StatusCode::FORBIDDEN.into_response();
        };
        let body = async_stream::stream! {
            let _permit = permit;
            yield Ok::<_, std::convert::Infallible>(hyper::body::Bytes::from_static(b"held"));
            std::future::pending::<()>().await;
        };
        axum::body::Body::from_stream(body).into_response()
    }

    #[tokio::test]
    async fn startup_never_recovers_pending_delivery_without_exclusive_ownership() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        recover_before_listening(&state).await.unwrap();
        let room = RoomKey::new("replica");
        {
            let mut store = state.rooms.lock().unwrap();
            store
                .provision_room_replica(
                    &room,
                    "Replica",
                    "nodekey:ordering",
                    &[RoomParticipant {
                        id: "alice".into(),
                        kind: RoomParticipantKind::Human,
                        display_name: "Alice".into(),
                    }],
                    chrono::Utc::now(),
                )
                .unwrap();
            let local = store
                .authority_enroll([1; 32], "nodekey:alice", 1, "alice")
                .unwrap();
            let ordering = store
                .authority_enroll([2; 32], "nodekey:ordering", 2, "owner")
                .unwrap();
            let generation = store.begin_replica_import(&room).unwrap();
            assert!(store.finish_replica_import(&room, generation).unwrap());
            store
                .begin_replica_delivery(&room, &"ab".repeat(32), &local, &ordering)
                .unwrap();
        }
        assert!(recover_before_listening(&state).await.is_err());
        assert_eq!(
            state
                .rooms
                .lock()
                .unwrap()
                .pending_replica_deliveries()
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn pending_revoke_can_be_released_only_by_its_exact_tls_pin() {
        let (_tls_dir, alice, bob, alice_pin, bob_pin) = crate::room_tls::tests::fixture();
        let temp = tempfile::tempdir().unwrap();
        let mut state = crate::tests::fake_convene_state(&temp);
        state.rooms = std::sync::Arc::new(std::sync::Mutex::new(
            SqliteRoomStore::open_multiplayer_exclusive(temp.path().join("ordering-release.db"))
                .unwrap(),
        ));
        let room = RoomKey::new("shared");
        let token = "ab".repeat(32);
        let accepted_id = "12".repeat(32);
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
                .configure_room_replication(&room, "nodekey:ordering", true)
                .unwrap();
            store
                .append_message(
                    &room,
                    "alice",
                    RoomParticipantKind::Human,
                    ocean_core::RoomMessageKind::Message,
                    "authoritative snapshot",
                    chrono::Utc::now(),
                )
                .unwrap();
            let alice = store
                .authority_enroll(*alice_pin.as_bytes(), "nodekey:alice", 1, "alice")
                .unwrap();
            store
                .submit_replicated_human_message_bound(
                    &room,
                    "nodekey:alice",
                    "alice",
                    1,
                    &accepted_id,
                    "accepted original",
                    chrono::Utc::now(),
                    &alice,
                )
                .unwrap();
            alice
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let listener = crate::room_tls::RoomTlsListener::new(listener, bob.clone());
        let app = Router::new()
            .route(
                "/v1/rooms/persistent/{key}/replication/delivery-events",
                post(delivery_events),
            )
            .route(
                "/v1/rooms/persistent/{key}/replication/delivery-receipt",
                post(delivery_receipt),
            )
            .route(
                "/v1/rooms/persistent/{key}/replication/delivery-transcript",
                post(delivery_transcript),
            )
            .route(
                "/v1/rooms/persistent/{key}/replication/delivery-read",
                post(token_test_read),
            )
            .route(
                "/v1/rooms/persistent/{key}/replication/delivery-reserve",
                post(reserve),
            )
            .route(
                "/v1/rooms/persistent/{key}/replication/delivery-release",
                post(release),
            )
            .with_state(state.clone())
            .layer(Extension(PeerIdentity {
                node_key: enrollment.node_key.clone(),
                user_id: enrollment.user_id,
                member_id: enrollment.member_id.clone(),
            }))
            .layer(Extension(enrollment));
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<RoomConnectionInfo>(),
            )
            .await
            .unwrap();
        });
        async fn request(
            tls: &crate::room_tls::RoomTls,
            address: std::net::SocketAddr,
            pin: &crate::room_tls::CertificatePin,
            token: &str,
            operation: &str,
        ) -> Vec<u8> {
            let mut client = tls
                .connect(
                    TcpStream::connect(address).await.unwrap(),
                    "ocean-room.test".into(),
                    pin,
                )
                .await
                .unwrap();
            let body = serde_json::json!({"token":token}).to_string();
            let request = format!("POST /v1/rooms/persistent/shared/replication/delivery-{operation} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
            client.write_all(request.as_bytes()).await.unwrap();
            let mut response = Vec::new();
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                client.read_to_end(&mut response),
            )
            .await
            .unwrap()
            .unwrap();
            response
        }
        let wrong = request(&bob, address, &bob_pin, &token, "reserve").await;
        assert!(std::str::from_utf8(&wrong)
            .unwrap()
            .starts_with("HTTP/1.1 403"));
        let stream_token = "cd".repeat(32);
        let reserved = request(&alice, address, &bob_pin, &stream_token, "reserve").await;
        assert!(std::str::from_utf8(&reserved)
            .unwrap()
            .starts_with("HTTP/1.1 204"));
        let mut ordering_read = alice
            .connect(
                TcpStream::connect(address).await.unwrap(),
                "ocean-room.test".into(),
                &bob_pin,
            )
            .await
            .unwrap();
        let body = serde_json::json!({"token": stream_token}).to_string();
        ordering_read.write_all(format!("POST /v1/rooms/persistent/shared/replication/delivery-read HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}", body.len(), body).as_bytes()).await.unwrap();
        let mut initial = [0u8; 1024];
        let count = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            ordering_read.read(&mut initial),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(std::str::from_utf8(&initial[..count])
            .unwrap()
            .starts_with("HTTP/1.1 200"));
        let released = request(&alice, address, &bob_pin, &stream_token, "release").await;
        assert!(std::str::from_utf8(&released)
            .unwrap()
            .starts_with("HTTP/1.1 204"));
        let mut remaining = Vec::new();
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            ordering_read.read_to_end(&mut remaining),
        )
        .await
        .unwrap();
        let replay = request(&alice, address, &bob_pin, &stream_token, "read").await;
        assert!(std::str::from_utf8(&replay)
            .unwrap()
            .starts_with("HTTP/1.1 403"));
        let transcript_token = "ef".repeat(32);
        let reserved = request(&alice, address, &bob_pin, &transcript_token, "reserve").await;
        assert!(std::str::from_utf8(&reserved)
            .unwrap()
            .starts_with("HTTP/1.1 204"));
        let transcript = request(&alice, address, &bob_pin, &transcript_token, "transcript").await;
        assert!(std::str::from_utf8(&transcript)
            .unwrap()
            .starts_with("HTTP/1.1 200"));
        let released = request(&alice, address, &bob_pin, &transcript_token, "release").await;
        assert!(std::str::from_utf8(&released)
            .unwrap()
            .starts_with("HTTP/1.1 204"));
        let replay = request(&alice, address, &bob_pin, &transcript_token, "transcript").await;
        assert!(std::str::from_utf8(&replay)
            .unwrap()
            .starts_with("HTTP/1.1 403"));
        let replica_path = temp.path().join("replica-release.db");
        {
            let mut replica = SqliteRoomStore::open(&replica_path).unwrap();
            replica
                .provision_room_replica(
                    &room,
                    "Shared",
                    "nodekey:ordering",
                    &[RoomParticipant {
                        id: "alice".into(),
                        kind: RoomParticipantKind::Human,
                        display_name: "Alice".into(),
                    }],
                    chrono::Utc::now(),
                )
                .unwrap();
            let local = replica
                .authority_enroll(*alice_pin.as_bytes(), "nodekey:alice", 1, "alice")
                .unwrap();
            let ordering = replica
                .authority_enroll(*bob_pin.as_bytes(), "nodekey:ordering", 2, "owner")
                .unwrap();
            let import = replica.begin_replica_import(&room).unwrap();
            assert!(replica.finish_replica_import(&room, import).unwrap());
            replica
                .begin_replica_delivery(&room, &token, &local, &ordering)
                .unwrap();
        }
        let replica_state_dir = tempfile::tempdir().unwrap();
        let mut replica_state = crate::tests::fake_convene_state(&replica_state_dir);
        replica_state.rooms = std::sync::Arc::new(std::sync::Mutex::new(
            SqliteRoomStore::open_multiplayer_exclusive(&replica_path).unwrap(),
        ));
        {
            let mut replica = replica_state.rooms.lock().unwrap();
            let generation = replica.begin_replica_import(&room).unwrap();
            assert!(replica.finish_replica_import(&room, generation).unwrap());
        }
        let transport = std::sync::Arc::new(crate::room_replication::TailnetHttpTransport {
            address,
            ordering_node: "nodekey:ordering".into(),
            provider: std::sync::Arc::new(crate::tailnet::TailscaleLocalApi::new(
                temp.path().join("unused.sock"),
            )),
            tls: Some(crate::room_replication::ReplicaTls {
                tls: alice.clone(),
                server_name: "ocean-room.test".into(),
                rooms: replica_state.rooms.clone(),
            }),
        });
        let mut item = replica_state
            .rooms
            .lock()
            .unwrap()
            .pending_replica_deliveries()
            .unwrap()
            .pop()
            .unwrap();
        // Exercise the whole reserved snapshot over separate downstream and
        // ordering TLS sockets. The route exists only in this fixture.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let replica_address = listener.local_addr().unwrap();
        let listener = crate::room_tls::RoomTlsListener::new(listener, alice.clone());
        let replica_local = replica_state
            .rooms
            .lock()
            .unwrap()
            .authority_lookup(alice_pin.as_bytes())
            .unwrap()
            .unwrap();
        let replica_app = Router::new().route(
            "/read/{kind}",
            axum::routing::get({
                let state = replica_state.clone();
                let transport = transport.clone();
                let room = room.clone();
                let local = replica_local;
                let event_id = accepted_id.clone();
                move |ConnectInfo(connection): ConnectInfo<RoomConnectionInfo>,
                      Path(kind): Path<String>| {
                    let state = state.clone();
                    let transport = transport.clone();
                    let room = room.clone();
                    let local = local.clone();
                    let event_id = event_id.clone();
                    async move {
                        let read = match kind.as_str() {
                            "snapshot" => crate::room_replica_conduit::OrderingRead::Snapshot {
                                after_seq: None,
                            },
                            "events" => crate::room_replica_conduit::OrderingRead::Events {
                                after_seq: None,
                            },
                            "receipt" => {
                                crate::room_replica_conduit::OrderingRead::Receipt { event_id }
                            }
                            _ => return StatusCode::NOT_FOUND.into_response(),
                        };
                        crate::room_replica_conduit::reserved_read(
                            state, transport, room, local, connection, read,
                        )
                        .await
                        .unwrap_or_else(|error| panic!("reserved snapshot failed: {error:#}"))
                    }
                }
            }),
        );
        let replica_server = tokio::spawn(async move {
            axum::serve(
                listener,
                replica_app.into_make_service_with_connect_info::<RoomConnectionInfo>(),
            )
            .await
            .unwrap();
        });
        let mut snapshot_client = alice
            .connect(
                TcpStream::connect(replica_address).await.unwrap(),
                "ocean-room.test".into(),
                &alice_pin,
            )
            .await
            .unwrap();
        snapshot_client
            .write_all(
                b"GET /read/snapshot HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let mut snapshot = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            snapshot_client.read_to_end(&mut snapshot),
        )
        .await
        .unwrap()
        .unwrap();
        let snapshot = std::str::from_utf8(&snapshot).unwrap();
        assert!(snapshot.starts_with("HTTP/1.1 200"));
        assert!(snapshot.contains("authoritative snapshot"));
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if replica_state
                    .rooms
                    .lock()
                    .unwrap()
                    .pending_replica_deliveries()
                    .unwrap()
                    .len()
                    == 1
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let mut receipt_client = alice
            .connect(
                TcpStream::connect(replica_address).await.unwrap(),
                "ocean-room.test".into(),
                &alice_pin,
            )
            .await
            .unwrap();
        receipt_client
            .write_all(
                b"GET /read/receipt HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let mut receipt = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            receipt_client.read_to_end(&mut receipt),
        )
        .await
        .unwrap()
        .unwrap();
        let receipt = std::str::from_utf8(&receipt).unwrap();
        assert!(receipt.starts_with("HTTP/1.1 200"));
        assert!(receipt.contains(&accepted_id));
        assert!(receipt.contains("\"state\":\"accepted\""));
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if replica_state
                    .rooms
                    .lock()
                    .unwrap()
                    .pending_replica_deliveries()
                    .unwrap()
                    .len()
                    == 1
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let mut events_client = alice
            .connect(
                TcpStream::connect(replica_address).await.unwrap(),
                "ocean-room.test".into(),
                &alice_pin,
            )
            .await
            .unwrap();
        events_client
            .write_all(b"GET /read/events HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut events = Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while !events
                .windows(b"authoritative snapshot".len())
                .any(|window| window == b"authoritative snapshot")
            {
                let mut chunk = [0u8; 2048];
                let count = events_client.read(&mut chunk).await.unwrap();
                assert!(count > 0, "reserved SSE ended before replay");
                events.extend_from_slice(&chunk[..count]);
            }
        })
        .await
        .unwrap();
        assert!(std::str::from_utf8(&events)
            .unwrap()
            .starts_with("HTTP/1.1 200"));
        assert_eq!(
            replica_state
                .rooms
                .lock()
                .unwrap()
                .pending_replica_deliveries()
                .unwrap()
                .len(),
            2
        );
        drop(events_client);
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if replica_state
                    .rooms
                    .lock()
                    .unwrap()
                    .pending_replica_deliveries()
                    .unwrap()
                    .len()
                    == 1
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        replica_server.abort();
        let _ = replica_server.await;
        reserve_over_tls(&transport, &item).await.unwrap();
        assert!(reserve_over_tls(&transport, &item).await.is_err());
        {
            let mut replica = replica_state.rooms.lock().unwrap();
            assert!(replica
                .authority_begin_revoke(alice_pin.as_bytes())
                .unwrap());
            assert!(replica.authority_revoke(alice_pin.as_bytes()).is_err());
        }
        {
            let mut store = state.rooms.lock().unwrap();
            assert!(store.authority_begin_revoke(alice_pin.as_bytes()).unwrap());
            assert!(store
                .authority_lookup(alice_pin.as_bytes())
                .unwrap()
                .is_none());
            assert!(store.authority_revoke(alice_pin.as_bytes()).is_err());
        }
        let wrong = request(&bob, address, &bob_pin, &token, "release").await;
        assert!(std::str::from_utf8(&wrong)
            .unwrap()
            .starts_with("HTTP/1.1 404"));
        assert!(state
            .rooms
            .lock()
            .unwrap()
            .authority_revoke(alice_pin.as_bytes())
            .is_err());
        item.ordering_certificate = *alice_pin.as_bytes();
        assert!(release_over_tls(&transport, &item).await.is_err());
        item.ordering_certificate = *bob_pin.as_bytes();
        item.local_certificate = *bob_pin.as_bytes();
        assert!(release_over_tls(&transport, &item).await.is_err());
        item.local_certificate = *alice_pin.as_bytes();
        // Keep a second, real TLS downstream response open while settlement
        // waits. Neither side may finalize its pending revocation yet.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let downstream_address = listener.local_addr().unwrap();
        let listener = crate::room_tls::RoomTlsListener::new(listener, bob.clone());
        let (closer_tx, closer_rx) = tokio::sync::oneshot::channel();
        let closer_tx = std::sync::Arc::new(std::sync::Mutex::new(Some(closer_tx)));
        let app = Router::new().route("/", axum::routing::get({
            let closer_tx = closer_tx.clone();
            move |ConnectInfo(info): ConnectInfo<RoomConnectionInfo>| {
                let closer_tx = closer_tx.clone();
                async move {
                    closer_tx.lock().unwrap().take().unwrap().send(info).unwrap();
                    let body = async_stream::stream! {
                        yield Ok::<_, std::convert::Infallible>(hyper::body::Bytes::from_static(b"open"));
                        std::future::pending::<()>().await;
                    };
                    axum::body::Body::from_stream(body)
                }
            }
        }));
        let downstream_server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<RoomConnectionInfo>(),
            )
            .await
            .unwrap();
        });
        let mut client = alice
            .connect(
                TcpStream::connect(downstream_address).await.unwrap(),
                "ocean-room.test".into(),
                &bob_pin,
            )
            .await
            .unwrap();
        client
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let downstream = tokio::time::timeout(std::time::Duration::from_secs(2), closer_rx)
            .await
            .unwrap()
            .unwrap();
        let closer = downstream.closer.clone().unwrap();
        let mut settlement = tokio::spawn({
            let state = replica_state.clone();
            let transport = transport.clone();
            let item = item.clone();
            async move { settle_after_downstream(&state, &transport, &item, &downstream).await }
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut settlement)
                .await
                .is_err()
        );
        assert!(state
            .rooms
            .lock()
            .unwrap()
            .authority_revoke(alice_pin.as_bytes())
            .is_err());
        assert!(replica_state
            .rooms
            .lock()
            .unwrap()
            .authority_revoke(alice_pin.as_bytes())
            .is_err());
        closer.close().unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), settlement)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        // A lost acknowledgement may be retried without changing its result.
        release_over_tls(&transport, &item).await.unwrap();
        assert!(replica_state
            .rooms
            .lock()
            .unwrap()
            .pending_replica_deliveries()
            .unwrap()
            .is_empty());
        assert!(replica_state
            .rooms
            .lock()
            .unwrap()
            .authority_revoke(alice_pin.as_bytes())
            .unwrap());
        assert!(state
            .rooms
            .lock()
            .unwrap()
            .authority_revoke(alice_pin.as_bytes())
            .unwrap());
        server.abort();
        let _ = server.await;
        downstream_server.abort();
        let _ = downstream_server.await;
    }
}
