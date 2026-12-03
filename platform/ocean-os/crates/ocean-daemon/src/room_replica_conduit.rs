//! Untimed, ordering-served room reads. This conduit never authorizes a read
//! from a replica's cached roster or transcript. The ordering daemon checks
//! the certificate on the live mTLS connection and owns its response permit.
//! This module is not exposed to clients until the local listener can supply
//! the exact client socket closer and the complete room-router fence is ready.
#![allow(dead_code)]

use std::{sync::Arc, time::Duration};

use anyhow::{anyhow, ensure, Result};
use axum::{
    body::Body,
    extract::{ConnectInfo, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension,
};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use ocean_core::RoomKey;
use ocean_store::AuthorityEnrollment;

use crate::{
    persistent_rooms::with_rooms_handle,
    room_replication::TailnetHttpTransport,
    room_tls::{ConnectionCloser, RoomConnectionInfo},
    tailnet::PeerIdentity,
    AppState,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;
const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// Only explicitly understood ordering-node endpoints can cross this conduit.
/// Browser-provided URLs, headers and methods never reach the ordering peer.
#[derive(Clone)]
pub(crate) enum OrderingRead {
    Snapshot { after_seq: Option<u64> },
    Events { after_seq: Option<u64> },
    Receipt { event_id: String },
}

struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);
impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(crate) fn local_authority(
    state: &AppState,
    room: &RoomKey,
    local: &AuthorityEnrollment,
    ordering: &AuthorityEnrollment,
) -> bool {
    with_rooms_handle(&state.rooms, |store| {
        Ok::<bool, ocean_store::RoomStoreError>(
            store.authority_lookup(&local.certificate_sha256)?.as_ref() == Some(local)
                && store
                    .authority_lookup(&ordering.certificate_sha256)?
                    .as_ref()
                    == Some(ordering)
                && store.room_replication_config(room)? == Some((ordering.node_key.clone(), false))
                && store.authority_room_member(room, &local.member_id)?,
        )
    })
    .unwrap_or(false)
}

pub(crate) fn replica_room(state: &AppState, room: &RoomKey) -> Result<bool> {
    Ok(
        with_rooms_handle(&state.rooms, |store| store.room_replication_config(room))?
            .is_some_and(|(_, ordering)| !ordering),
    )
}

/// Experimental reservation-bound reads over two direct mTLS connections.
/// The caller must pass the very same accepted downstream socket on which its
/// response will be sent. No production route calls this until the reserve,
/// transcript, and pending-revoke release endpoints have been reviewed.
pub(crate) async fn reserved_snapshot(
    state: AppState,
    transport: Arc<TailnetHttpTransport>,
    room: RoomKey,
    local: AuthorityEnrollment,
    downstream: RoomConnectionInfo,
    after_seq: Option<u64>,
) -> Result<Response> {
    reserved_read(
        state,
        transport,
        room,
        local,
        downstream,
        OrderingRead::Snapshot { after_seq },
    )
    .await
}

pub(crate) async fn reserved_read(
    state: AppState,
    transport: Arc<TailnetHttpTransport>,
    room: RoomKey,
    local: AuthorityEnrollment,
    downstream: RoomConnectionInfo,
    read: OrderingRead,
) -> Result<Response> {
    if let OrderingRead::Receipt { event_id } = &read {
        ensure!(
            event_id.len() == 64
                && event_id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid receipt identity"
        );
    }
    ensure!(
        downstream
            .certificate
            .as_ref()
            .is_some_and(|pin| pin.as_bytes() == &local.certificate_sha256),
        "downstream identity mismatch"
    );
    let closer = downstream
        .closer
        .clone()
        .ok_or_else(|| anyhow!("downstream connection unavailable"))?;
    let (_, ordering) =
        tokio::time::timeout(CONNECT_TIMEOUT, transport.connect_live_tls()).await??;
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|_| anyhow!("delivery token unavailable"))?;
    let token: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let item = with_rooms_handle(&state.rooms, |store| {
        if !store.has_multiplayer_exclusive_ownership() {
            return Err(ocean_store::RoomStoreError::Encode(
                "exclusive multiplayer ownership required".into(),
            ));
        }
        store.begin_replica_delivery(&room, &token, &local, &ordering)?;
        store
            .pending_replica_deliveries()?
            .into_iter()
            .find(|item| item.token == token)
            .ok_or_else(|| {
                ocean_store::RoomStoreError::Encode("replica obligation unavailable".into())
            })
    })?;
    // Establish the recovery owner before any request can reach ordering. The
    // task survives a dropped request, and startup recovery handles a crash.
    tokio::spawn({
        let state = state.clone();
        let transport = transport.clone();
        let item = item.clone();
        let downstream = downstream.clone();
        async move {
            if crate::room_delivery_release::settle_after_downstream(
                &state,
                &transport,
                &item,
                &downstream,
            )
            .await
            .is_err()
            {
                tracing::warn!("replica delivery release remains pending");
            }
        }
    });
    let result = async {
        crate::room_delivery_release::reserve_over_tls(&transport, &item).await?;
        let (upstream, current) = tokio::time::timeout(CONNECT_TIMEOUT, transport.connect_live_tls()).await??;
        ensure!(current == ordering, "ordering identity changed");
        let permit = state.room_authority_fence.acquire_connection(local.certificate_sha256, closer.clone(), || {
            with_rooms_handle(&state.rooms, |store| store.replica_live_authority(&room, &ordering, &local)).unwrap_or(false)
        }).await?.ok_or_else(|| anyhow!("replica authority unavailable"))?;
        let (mut sender, connection) = tokio::time::timeout(CONNECT_TIMEOUT,
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(upstream))).await??;
        let driver = AbortOnDrop(tokio::spawn(async move { let _ = connection.await; }));
        let mut url = reqwest::Url::parse(&format!("http://{}/", transport.address))?;
        let (action, payload, content_type, limit, streaming) = match &read {
            OrderingRead::Snapshot { after_seq } => ("delivery-transcript", serde_json::json!({"token": item.token, "after_seq": after_seq}), "application/json", 4 * 1024 * 1024, false),
            OrderingRead::Events { after_seq } => ("delivery-events", serde_json::json!({"token": item.token, "after_seq": after_seq}), "text/event-stream", MAX_FRAME_BYTES, true),
            OrderingRead::Receipt { event_id } => ("delivery-receipt", serde_json::json!({"token": item.token, "event_id": event_id}), "application/json", 16 * 1024, false),
        };
        url.path_segments_mut().map_err(|_| anyhow!("invalid ordering address"))?.extend([
            "v1", "rooms", "persistent", room.as_str(), "replication", action
        ]);
        let body = serde_json::to_vec(&payload)?;
        let request = hyper::Request::builder().method(hyper::Method::POST).uri(url.path())
            .header(header::HOST, transport.address.to_string()).header(header::CONTENT_TYPE, "application/json")
            .header(header::CONNECTION, "close").body(Full::new(Bytes::from(body)))?;
        let response = tokio::time::timeout(CONNECT_TIMEOUT, sender.send_request(request)).await??;
        let status = response.status();
        ensure!(status == StatusCode::OK || (matches!(&read, OrderingRead::Receipt { .. }) && status == StatusCode::NOT_FOUND), "ordering denied reserved read");
        ensure!(response.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.split(';').next() == Some(content_type)), "invalid ordering response type");
        let mut upstream_body = response.into_body();
        let source = async_stream::stream! {
            let _driver = driver;
            let _sender = sender;
            let mut total = 0usize;
            while let Some(frame) = upstream_body.frame().await {
                let frame = match frame { Ok(frame) => frame, Err(error) => { yield Err(std::io::Error::other(error)); break; } };
                let Ok(bytes) = frame.into_data() else { continue };
                total = match total.checked_add(bytes.len()) { Some(total) => total, None => { yield Err(std::io::Error::other("ordering response size overflow")); break; } };
                if bytes.len() > limit || (!streaming && total > limit) { yield Err(std::io::Error::other("ordering response exceeds size limit")); break; }
                yield Ok::<Bytes, std::io::Error>(bytes);
            }
        };
        let protected = crate::room_permit::guarded_stream(source, permit, move || {
            with_rooms_handle(&state.rooms, |store| store.replica_live_authority(&room, &ordering, &local)).unwrap_or(false)
        });
        Ok(Response::builder().status(status).header(header::CONTENT_TYPE, content_type)
            .header(header::CACHE_CONTROL, "no-store").header(header::CONNECTION, "close")
            .body(Body::from_stream(protected))?)
    }.await;
    if result.is_err() {
        let _ = closer.close();
    }
    result
}

/// Require the certificate and close handle from this exact accepted mTLS
/// connection. A browser-supplied header or a loopback session is not a peer.
pub(crate) fn bound_downstream(
    peer: Option<Extension<PeerIdentity>>,
    enrollment: Option<Extension<AuthorityEnrollment>>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
) -> Option<(AuthorityEnrollment, Arc<ConnectionCloser>)> {
    let (Extension(peer), Extension(enrollment), Extension(ConnectInfo(connection))) =
        (peer?, enrollment?, connection?);
    let certificate = connection.certificate?;
    if certificate.as_bytes() != &enrollment.certificate_sha256
        || peer.node_key != enrollment.node_key
        || peer.user_id != enrollment.user_id
        || peer.member_id != enrollment.member_id
    {
        return None;
    }
    Some((enrollment, connection.closer?))
}

/// Existing replication snapshot route, dispatched by durable room role. A
/// replica streams from its configured ordering node; an ordering node serves
/// the transactional certificate-bound snapshot directly. Outer authorization
/// remains closed until all room routes have complete delivery fencing.
pub(crate) async fn transcript_dispatch(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    enrollment: Option<Extension<AuthorityEnrollment>>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
    Path(raw_room): Path<String>,
    Query(page): Query<crate::room_replication::Page>,
) -> Response {
    let room = RoomKey::new(&raw_room);
    match replica_room(&state, &room) {
        Ok(false) => {
            crate::room_replication::transcript_authenticated(
                State(state),
                Extension(peer),
                enrollment,
                connection,
                Path(raw_room),
                Query(page),
            )
            .await
        }
        Ok(true) => {
            let Some((local, closer)) =
                bound_downstream(Some(Extension(peer)), enrollment, connection)
            else {
                return StatusCode::UNAUTHORIZED.into_response();
            };
            let transport = crate::room_replication::configured_client_transport(
                state.runtime.config_dir(),
                state.rooms.clone(),
                &room,
            );
            let Ok(transport) = transport else {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            };
            forward(
                state,
                transport,
                room,
                local,
                closer,
                OrderingRead::Snapshot {
                    after_seq: page.after_seq,
                },
            )
            .await
            .unwrap_or_else(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())
        }
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

/// Existing room-event route with the same direct ordering conduit on replicas.
/// It forwards only the ordering stream and never a cached replica event feed.
pub(crate) async fn events_dispatch(
    State(state): State<AppState>,
    Path(raw_room): Path<String>,
    Query(query): Query<crate::persistent_rooms::RoomEventsQuery>,
    headers: HeaderMap,
    peer: Option<Extension<PeerIdentity>>,
    enrollment: Option<Extension<AuthorityEnrollment>>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
) -> Response {
    let room = RoomKey::new(&raw_room);
    match replica_room(&state, &room) {
        Ok(false) => {
            crate::room_ordering_sse::events(
                State(state),
                Path(raw_room),
                Query(query),
                headers,
                enrollment,
                connection,
            )
            .await
        }
        Ok(true) => {
            let after_seq = match crate::persistent_rooms::room_resume_seq(&headers, &query) {
                Ok(value) => value,
                Err(error) => return error.into_response(),
            };
            let Some((local, closer)) = bound_downstream(peer, enrollment, connection) else {
                return StatusCode::UNAUTHORIZED.into_response();
            };
            let transport = crate::room_replication::configured_client_transport(
                state.runtime.config_dir(),
                state.rooms.clone(),
                &room,
            );
            let Ok(transport) = transport else {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            };
            forward(
                state,
                transport,
                room,
                local,
                closer,
                OrderingRead::Events { after_seq },
            )
            .await
            .unwrap_or_else(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())
        }
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

/// Client receipt reads on a replica always consult the ordering node over
/// the authenticated conduit. A local outbox or cached roster alone is never
/// enough to report acceptance or rejection.
pub(crate) async fn receipt_dispatch(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    enrollment: Option<Extension<AuthorityEnrollment>>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
    Path((raw_room, event_id)): Path<(String, String)>,
) -> Response {
    let room = RoomKey::new(&raw_room);
    match replica_room(&state, &room) {
        Ok(false) => {
            crate::room_ordering_receipt::get(
                State(state),
                Extension(peer),
                enrollment,
                connection,
                Path((raw_room, event_id)),
            )
            .await
        }
        Ok(true) => {
            let Some((local, closer)) =
                bound_downstream(Some(Extension(peer)), enrollment, connection)
            else {
                return StatusCode::UNAUTHORIZED.into_response();
            };
            let transport = crate::room_replication::configured_client_transport(
                state.runtime.config_dir(),
                state.rooms.clone(),
                &room,
            );
            let Ok(transport) = transport else {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            };
            forward(
                state,
                transport,
                room,
                local,
                closer,
                OrderingRead::Receipt { event_id },
            )
            .await
            .unwrap_or_else(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())
        }
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

/// Connect directly to the configured, pinned ordering node and stream its
/// authoritative response. Both the downstream socket and local principal
/// are fenced until the body is dropped. The upstream must separately hold
/// its own certificate-bound response permit and shut its socket on revoke.
///
/// Bytes already emitted by the ordering daemon before revocation may remain
/// in transport/client buffers; no conduit can retract those bytes. This is
/// an ordering-served read, not a proof that cached replica reads are fresh.
pub(crate) async fn forward(
    state: AppState,
    transport: TailnetHttpTransport,
    room: RoomKey,
    local: AuthorityEnrollment,
    downstream: Arc<ConnectionCloser>,
    read: OrderingRead,
) -> Result<Response> {
    ensure!(
        !room.as_str().is_empty() && room.as_str().trim() == room.as_str(),
        "invalid room"
    );
    let tls = transport
        .tls
        .as_ref()
        .ok_or_else(|| anyhow!("ordering TLS unavailable"))?;
    ensure!(
        tls.tls.local_pin().as_bytes() == &local.certificate_sha256,
        "local TLS credential does not match session"
    );
    ensure!(
        transport.ordering_node != local.node_key,
        "ordering node cannot be the local replica"
    );
    let (upstream, ordering) =
        tokio::time::timeout(CONNECT_TIMEOUT, transport.connect_live_tls()).await??;
    let permit = state
        .room_authority_fence
        .acquire_stream(local.certificate_sha256, downstream, || {
            local_authority(&state, &room, &local, &ordering)
        })
        .await?
        .ok_or_else(|| anyhow!("replica authority unavailable"))?;

    let (mut sender, connection) = tokio::time::timeout(
        CONNECT_TIMEOUT,
        hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(upstream)),
    )
    .await??;
    let driver = AbortOnDrop(tokio::spawn(async move {
        let _ = connection.await;
    }));
    let mut url = reqwest::Url::parse(&format!("http://{}/", transport.address))?;
    {
        let mut path = url
            .path_segments_mut()
            .map_err(|_| anyhow!("invalid ordering address"))?;
        path.extend(["v1", "rooms", "persistent", room.as_str()]);
        match &read {
            OrderingRead::Snapshot { .. } => {
                path.extend(["replication", "transcript"]);
            }
            OrderingRead::Events { .. } => {
                path.push("events");
            }
            OrderingRead::Receipt { event_id } => {
                ensure!(
                    event_id.len() == 64
                        && event_id
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                    "invalid receipt identity"
                );
                path.extend(["replication", "receipts", event_id]);
            }
        }
    }
    let after = match &read {
        OrderingRead::Snapshot { after_seq } | OrderingRead::Events { after_seq } => *after_seq,
        OrderingRead::Receipt { .. } => None,
    };
    if let Some(seq) = after {
        url.query_pairs_mut()
            .append_pair("after_seq", &seq.to_string());
    }
    let path = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    let request = hyper::Request::builder()
        .method(hyper::Method::GET)
        .uri(path)
        .header(header::HOST, transport.address.to_string())
        .header(header::CONNECTION, "close")
        .body(Full::new(Bytes::new()))?;
    let response = tokio::time::timeout(CONNECT_TIMEOUT, sender.send_request(request)).await??;
    let status = response.status();
    ensure!(
        status == StatusCode::OK
            || (matches!(&read, OrderingRead::Receipt { .. }) && status == StatusCode::NOT_FOUND),
        "ordering node denied read"
    );
    let expected_type = match &read {
        OrderingRead::Snapshot { .. } => "application/json",
        OrderingRead::Events { .. } => "text/event-stream",
        OrderingRead::Receipt { .. } => "application/json",
    };
    let actual_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    ensure!(
        actual_type.split(';').next() == Some(expected_type),
        "invalid ordering response type"
    );
    if !matches!(&read, OrderingRead::Events { .. }) {
        let limit = if matches!(&read, OrderingRead::Receipt { .. }) {
            16 * 1024
        } else {
            MAX_SNAPSHOT_BYTES
        };
        ensure!(
            response
                .headers()
                .get(header::CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok())
                .is_none_or(|length| length <= limit as u64),
            "ordering snapshot exceeds size limit"
        );
    }
    ensure!(
        local_authority(&state, &room, &local, &ordering),
        "replica authority changed during request"
    );
    let mut upstream_body = response.into_body();
    let source = async_stream::stream! {
        // Keep the one-use HTTP connection alive exactly as long as the body.
        let _driver = driver;
        let _sender = sender;
        let mut total = 0usize;
        while let Some(frame) = upstream_body.frame().await {
            let frame = match frame {
                Ok(frame) => frame,
                Err(error) => {
                    yield Err(std::io::Error::other(error));
                    break;
                }
            };
            let Ok(bytes) = frame.into_data() else { continue };
            let frame_limit = match &read { OrderingRead::Snapshot { .. } => MAX_SNAPSHOT_BYTES, OrderingRead::Events { .. } => MAX_FRAME_BYTES, OrderingRead::Receipt { .. } => 16 * 1024 };
            total = match total.checked_add(bytes.len()) { Some(total) => total, None => {
                yield Err(std::io::Error::other("ordering response size overflow"));
                break;
            }};
            if bytes.len() > frame_limit || (!matches!(&read, OrderingRead::Events { .. }) && total > frame_limit) {
                yield Err(std::io::Error::other("ordering response exceeds size limit"));
                break;
            }
            yield Ok::<Bytes, std::io::Error>(bytes);
        }
    };
    let protected = crate::room_permit::guarded_stream(source, permit, move || {
        local_authority(&state, &room, &local, &ordering)
    });
    Ok(Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, expected_type)
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(protected))?)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{room_replication::ReplicaTls, tailnet::PeerIdentity};
    use axum::{routing::get, Extension, Router};
    use ocean_core::{RoomMessageKind, RoomParticipant, RoomParticipantKind};
    use ocean_store::RoomStore;

    #[tokio::test]
    async fn snapshot_is_ordering_served_and_revocation_denies_reconnect() {
        let (_tls_files, ordering_tls, replica_tls, ordering_pin, replica_pin) =
            crate::room_tls::tests::fixture();
        let ordering_dir = tempfile::tempdir().unwrap();
        let replica_dir = tempfile::tempdir().unwrap();
        let ordering_state = crate::tests::fake_convene_state(&ordering_dir);
        let replica_state = crate::tests::fake_convene_state(&replica_dir);
        let room = RoomKey::new("shared");
        let accepted_id = "ab".repeat(32);
        let now = chrono::Utc::now();
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let ordering_peer = {
            let mut store = ordering_state.rooms.lock().unwrap();
            store.create(room.clone(), "Shared", None, now).unwrap();
            store.add_participant(&room, bob.clone(), now).unwrap();
            store
                .configure_room_replication(&room, "nodekey:ordering", true)
                .unwrap();
            store
                .append_message(
                    &room,
                    "bob",
                    RoomParticipantKind::Human,
                    RoomMessageKind::Message,
                    "authoritative",
                    now,
                )
                .unwrap();
            let enrollment = store
                .authority_enroll(*replica_pin.as_bytes(), "nodekey:replica", 2, "bob")
                .unwrap();
            store
                .submit_replicated_human_message_bound(
                    &room,
                    "nodekey:replica",
                    "bob",
                    2,
                    &accepted_id,
                    "accepted",
                    now,
                    &enrollment,
                )
                .unwrap();
            enrollment
        };
        let local = {
            let mut store = replica_state.rooms.lock().unwrap();
            store
                .provision_room_replica(&room, "Shared", "nodekey:ordering", &[bob], now)
                .unwrap();
            store
                .authority_enroll(*ordering_pin.as_bytes(), "nodekey:ordering", 1, "alice")
                .unwrap();
            store
                .authority_enroll(*replica_pin.as_bytes(), "nodekey:replica", 2, "bob")
                .unwrap()
        };
        let peer = PeerIdentity {
            node_key: "nodekey:replica".into(),
            user_id: 2,
            member_id: "bob".into(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let listener = crate::room_tls::RoomTlsListener::new(listener, ordering_tls);
        let router = Router::new()
            .route(
                "/v1/rooms/persistent/{key}/replication/transcript",
                get(transcript_dispatch),
            )
            .route("/v1/rooms/persistent/{key}/events", get(events_dispatch))
            .route(
                "/v1/rooms/persistent/{key}/replication/receipts/{client_event_id}",
                get(receipt_dispatch),
            )
            .with_state(ordering_state.clone())
            .layer(Extension(ordering_peer.clone()))
            .layer(Extension(peer));
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<crate::room_tls::RoomConnectionInfo>(),
            )
            .await
            .unwrap();
        });
        let inbound = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _client = tokio::net::TcpStream::connect(inbound.local_addr().unwrap())
            .await
            .unwrap();
        let (socket, _) = inbound.accept().await.unwrap();
        let closer = Arc::new(ConnectionCloser::capture(&socket).unwrap());
        let transport = || TailnetHttpTransport {
            address,
            ordering_node: "nodekey:ordering".into(),
            provider: Arc::new(crate::tailnet::TailscaleLocalApi::from_config()),
            tls: Some(ReplicaTls {
                tls: replica_tls.clone(),
                server_name: "ocean-room.test".into(),
                rooms: replica_state.rooms.clone(),
            }),
        };
        // The local replica has never imported the message. The data must come
        // from the ordering daemon, over the certificate-bound connection.
        assert!(replica_state
            .rooms
            .lock()
            .unwrap()
            .transcript(&room, None)
            .unwrap()
            .iter()
            .all(|m| m.body != "authoritative"));
        let response = forward(
            replica_state.clone(),
            transport(),
            room.clone(),
            local.clone(),
            closer.clone(),
            OrderingRead::Snapshot { after_seq: None },
        )
        .await
        .unwrap();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let data: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(data["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["body"] == "authoritative"));
        let receipt = forward(
            replica_state.clone(),
            transport(),
            room.clone(),
            local.clone(),
            closer.clone(),
            OrderingRead::Receipt {
                event_id: accepted_id.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(receipt.status(), StatusCode::OK);
        let receipt: serde_json::Value =
            serde_json::from_slice(&receipt.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(receipt["client_event_id"], accepted_id);
        assert_eq!(receipt["state"], "accepted");
        assert_eq!(receipt["body_sha256"].as_str().unwrap().len(), 64);
        let missing = forward(
            replica_state.clone(),
            transport(),
            room.clone(),
            local.clone(),
            closer.clone(),
            OrderingRead::Receipt {
                event_id: "cd".repeat(32),
            },
        )
        .await
        .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        let missing: serde_json::Value =
            serde_json::from_slice(&missing.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(missing["error"], "receipt_not_found");
        let events = forward(
            replica_state.clone(),
            transport(),
            room.clone(),
            local.clone(),
            closer.clone(),
            OrderingRead::Events { after_seq: None },
        )
        .await
        .unwrap();
        let mut events = events.into_body();
        let first = tokio::time::timeout(Duration::from_secs(2), events.frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_data()
            .unwrap();
        assert!(std::str::from_utf8(&first)
            .unwrap()
            .contains("room_message"));
        ordering_state
            .rooms
            .lock()
            .unwrap()
            .authority_begin_revoke(replica_pin.as_bytes())
            .unwrap();
        ordering_state
            .room_authority_fence
            .revoke(*replica_pin.as_bytes(), || {
                ordering_state
                    .rooms
                    .lock()
                    .unwrap()
                    .authority_revoke(replica_pin.as_bytes())?;
                Ok(())
            })
            .await
            .unwrap();
        // Already emitted frames may be buffered in the network; newly
        // appended content must not be produced on the revoked stream.
        ordering_state
            .rooms
            .lock()
            .unwrap()
            .append_message(
                &room,
                "bob",
                RoomParticipantKind::Human,
                RoomMessageKind::Message,
                "after-revoke",
                now,
            )
            .unwrap();
        let remaining = tokio::time::timeout(Duration::from_secs(2), async {
            let mut data = Vec::new();
            while let Some(frame) = events.frame().await {
                let Ok(frame) = frame else { break };
                if let Ok(bytes) = frame.into_data() {
                    data.extend_from_slice(&bytes);
                }
            }
            data
        })
        .await
        .expect("revoked stream must terminate");
        assert!(!String::from_utf8_lossy(&remaining).contains("after-revoke"));
        assert!(forward(
            replica_state.clone(),
            transport(),
            room,
            local,
            closer,
            OrderingRead::Snapshot { after_seq: None }
        )
        .await
        .is_err());
        server.abort();
        let _ = server.await;
    }
}
