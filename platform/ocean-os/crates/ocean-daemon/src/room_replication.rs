//! Authenticated ordering-node transcript reads and replay-safe submissions.
use crate::{
    persistent_rooms::{publish_room_wake, with_rooms},
    tailnet::PeerIdentity,
    AppState,
};
use axum::{
    extract::{ConnectInfo, Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use ocean_core::RoomKey;
use serde::Deserialize;
use serde_json::{json, Value};

/// A replica receives the member-safe transcript view, not the ordering
/// daemon's raw local audit records. Preserve exact human attribution for
/// durable receipt reconciliation; malformed legacy authors fail closed.
pub(super) fn projected_replication_message(
    message: ocean_core::RoomMessage,
) -> anyhow::Result<ocean_core::RoomMessage> {
    anyhow::ensure!(
        message.federated.is_none(),
        "federated transcript cannot be replicated"
    );
    let author = message.author_id.clone();
    let kind = message.author_kind;
    let mut projected = crate::persistent_rooms::projected_room_message(message);
    anyhow::ensure!(
        kind != ocean_core::RoomParticipantKind::Human || projected.author_id == author,
        "human receipt author cannot be rendered exactly"
    );
    // Session IDs belong to the ordering daemon and are not replica authority.
    projected.session_id = None;
    Ok(projected)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Submission {
    event_id: String,
    body: String,
    expected_member: String,
    expected_user_id: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Page {
    pub(crate) after_seq: Option<u64>,
}

pub(crate) async fn submit(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    Path(key): Path<String>,
    Json(req): Json<Submission>,
) -> (StatusCode, Json<Value>) {
    if req.expected_member != peer.member_id || req.expected_user_id != peer.user_id {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok":false,"error":"replicated_member_changed"})),
        );
    }
    let room = RoomKey::new(key);
    let result = with_rooms(&state, |store| {
        store.submit_replicated_human_message(
            &room,
            &peer.node_key,
            &peer.member_id,
            peer.user_id,
            &req.event_id,
            &req.body,
            chrono::Utc::now(),
        )
    });
    match result {
        Ok(message) => {
            publish_room_wake(&state, &room, &message);
            (StatusCode::OK, Json(json!({"ok":true,"message":message})))
        }
        Err(_) => (
            StatusCode::CONFLICT,
            Json(json!({"ok":false,"error":"replicated_submission_rejected"})),
        ),
    }
}

pub(crate) async fn transcript(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    Path(key): Path<String>,
    Query(page): Query<Page>,
) -> (StatusCode, Json<Value>) {
    let room = RoomKey::new(key);
    let result = with_rooms(&state, |store| {
        store.authorized_replication_snapshot(&room, &peer.member_id, page.after_seq)
    });
    match result {
        Ok((name, roster, p)) => (
            StatusCode::OK,
            Json(
                json!({"ok":true,"name":name,"roster":roster,"messages":p.messages,"next_seq":p.next_seq,"has_more":p.has_more}),
            ),
        ),
        Err(_) => (
            StatusCode::CONFLICT,
            Json(json!({"ok":false,"error":"replication_unavailable"})),
        ),
    }
}

/// Transaction helper; production routes must call through
/// `room_mutation_response` to retain the socket permit through delivery.
pub(crate) async fn submit_authenticated(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    enrollment: Option<Extension<ocean_store::AuthorityEnrollment>>,
    Path(key): Path<String>,
    Json(req): Json<Submission>,
) -> (StatusCode, Json<Value>) {
    let Some(Extension(enrollment)) = enrollment else {
        return submit(State(state), Extension(peer), Path(key), Json(req)).await;
    };
    if req.expected_member != peer.member_id
        || req.expected_user_id != peer.user_id
        || enrollment.node_key != peer.node_key
        || enrollment.user_id != peer.user_id
        || enrollment.member_id != peer.member_id
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok":false,"error":"replicated_member_changed"})),
        );
    }
    let room = RoomKey::new(key);
    let result = with_rooms(&state, |store| {
        store.submit_replicated_human_message_bound(
            &room,
            &peer.node_key,
            &peer.member_id,
            peer.user_id,
            &req.event_id,
            &req.body,
            chrono::Utc::now(),
            &enrollment,
        )
    });
    match result {
        Ok(message) => {
            publish_room_wake(&state, &room, &message);
            (StatusCode::OK, Json(json!({"ok":true,"message":message})))
        }
        Err(_) => (
            StatusCode::CONFLICT,
            Json(json!({"ok":false,"error":"replicated_submission_rejected"})),
        ),
    }
}

/// Transaction helper for exact cancellation. If already committed, return
/// the original receipt. Production delivery requires `room_mutation_response`.
pub(crate) async fn cancel_authenticated(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    enrollment: Option<Extension<ocean_store::AuthorityEnrollment>>,
    Path(key): Path<String>,
    Json(req): Json<Submission>,
) -> (StatusCode, Json<Value>) {
    let Some(Extension(enrollment)) = enrollment else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"ok":false,"error":"connection_identity_required"})),
        );
    };
    if req.expected_member != peer.member_id
        || req.expected_user_id != peer.user_id
        || enrollment.node_key != peer.node_key
        || enrollment.user_id != peer.user_id
        || enrollment.member_id != peer.member_id
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok":false,"error":"replicated_member_changed"})),
        );
    }
    let room = RoomKey::new(key);
    let item = ocean_store::ReplicationPending {
        event_id: req.event_id,
        source_node: peer.node_key,
        author_id: peer.member_id,
        user_id: peer.user_id,
        body: req.body,
    };
    let result = with_rooms(&state, |store| {
        match store.cancel_ordering_message_bound(&room, &item, &enrollment)? {
            ocean_store::OrderingRejection::AlreadyAccepted => store
                .submit_replicated_human_message_bound(
                    &room,
                    &item.source_node,
                    &item.author_id,
                    item.user_id,
                    &item.event_id,
                    &item.body,
                    chrono::Utc::now(),
                    &enrollment,
                )
                .map(Some),
            ocean_store::OrderingRejection::Rejected => Ok(None),
        }
    });
    match result {
        Ok(Some(message)) => (StatusCode::OK, Json(json!({"ok":true,"message":message}))),
        Ok(None) => (
            StatusCode::OK,
            Json(
                json!({"ok":false,"rejection":ocean_store::ReplicationMessageRejection { item, reason: "cancelled_by_submitter".into() }}),
            ),
        ),
        Err(_) => (
            StatusCode::CONFLICT,
            Json(json!({"ok":false,"error":"message_cancellation_unresolved"})),
        ),
    }
}

/// Production snapshot: certificate membership is checked together with the
/// roster and data in one transaction; stale generations cannot read.
pub(crate) async fn transcript_authenticated(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    enrollment: Option<Extension<ocean_store::AuthorityEnrollment>>,
    connection: Option<Extension<ConnectInfo<crate::room_tls::RoomConnectionInfo>>>,
    Path(key): Path<String>,
    Query(page): Query<Page>,
) -> Response {
    let Some(Extension(enrollment)) = enrollment else {
        return transcript(State(state), Extension(peer), Path(key), Query(page))
            .await
            .into_response();
    };
    let Some(Extension(ConnectInfo(connection))) = connection else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let (Some(certificate), Some(closer)) = (connection.certificate, connection.closer) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if enrollment.node_key != peer.node_key
        || enrollment.user_id != peer.user_id
        || enrollment.member_id != peer.member_id
        || certificate.as_bytes() != &enrollment.certificate_sha256
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok":false,"error":"replication_unavailable"})),
        )
            .into_response();
    }
    let Ok(Some(permit)) = state
        .room_authority_fence
        .acquire_connection(enrollment.certificate_sha256, closer, || true)
        .await
    else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"ok":false,"error":"room_authority_unavailable"})),
        )
            .into_response();
    };
    let room = RoomKey::new(key);
    let result = with_rooms(&state, |store| {
        store.ordering_room_page_bound(&room, &enrollment, page.after_seq)
    });
    match result {
        Ok(p) => {
            let messages = match p
                .messages
                .into_iter()
                .map(projected_replication_message)
                .collect::<anyhow::Result<Vec<_>>>()
            {
                Ok(messages) => messages,
                Err(_) => return StatusCode::CONFLICT.into_response(),
            };
            let response = json!({"ok":true,"name":p.room.name,"roster":p.room.participants,"messages":messages,"next_seq":p.next_seq,"has_more":p.has_more});
            let Ok(bytes) = serde_json::to_vec(&response) else {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            if bytes.len() > 4 * 1024 * 1024 {
                return StatusCode::PAYLOAD_TOO_LARGE.into_response();
            }
            let source = tokio_stream::iter([Ok::<_, std::convert::Infallible>(
                hyper::body::Bytes::from(bytes),
            )]);
            let protected = crate::room_permit::guarded_stream(source, permit, move || {
                with_rooms(&state, |store| {
                    store.ordering_live_authority(&room, &enrollment)
                })
                .unwrap_or(false)
            });
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::CACHE_CONTROL, "no-store")
                .body(axum::body::Body::from_stream(protected))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Err(_) => (
            StatusCode::CONFLICT,
            Json(json!({"ok":false,"error":"replication_unavailable"})),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_core::{RoomMessageKind, RoomParticipant, RoomParticipantKind};
    use ocean_store::RoomStore;

    #[test]
    fn projected_wire_preserves_sequence_and_exact_human_receipts() {
        let room = RoomKey::new("shared");
        let now = chrono::Utc::now();
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let mut ordering = ocean_store::SqliteRoomStore::open_in_memory().unwrap();
        ordering.create(room.clone(), "Shared", None, now).unwrap();
        ordering.add_participant(&room, bob.clone(), now).unwrap();
        ordering
            .configure_room_replication(&room, "nodekey:owner", true)
            .unwrap();
        let mut replica = ocean_store::SqliteRoomStore::open_in_memory().unwrap();
        replica
            .provision_room_replica(&room, "Shared", "nodekey:owner", &[bob], now)
            .unwrap();
        replica
            .enqueue_replica_message(&room, "nodekey:bob", "bob", 2, "event", "hello")
            .unwrap();
        let pending = replica.pending_replica_messages(&room).unwrap().remove(0);
        let accepted = ordering
            .submit_replicated_human_message(&room, "nodekey:bob", "bob", 2, "event", "hello", now)
            .unwrap();
        ordering.append_message(&room, "system", RoomParticipantKind::System, RoomMessageKind::System,
            r#"{"type":"room.agent.authority","operator_principal":"PRIVATE_SENTINEL","decision_id":"PRIVATE_DECISION","capabilities":["PRIVATE_CAPABILITY"]}"#, now).unwrap();
        let raw = ordering.transcript(&room, None).unwrap();
        let projected: Vec<_> = raw
            .iter()
            .cloned()
            .map(projected_replication_message)
            .collect::<anyhow::Result<_>>()
            .unwrap();
        assert_eq!(
            projected.iter().map(|m| m.seq).collect::<Vec<_>>(),
            raw.iter().map(|m| m.seq).collect::<Vec<_>>()
        );
        assert_eq!(
            projected.iter().find(|m| m.seq == accepted.seq).unwrap(),
            &accepted
        );
        let audit = projected.last().unwrap();
        assert!(!audit.body.contains("PRIVATE_"));
        assert_eq!(audit.body, "[room agent authority audit]");
        for message in &projected {
            assert!(replica
                .ingest_replicated_room_message(&room, "nodekey:owner", message)
                .unwrap());
            assert!(!replica
                .ingest_replicated_room_message(&room, "nodekey:owner", message)
                .unwrap());
        }
        assert!(replica
            .confirm_replica_message(&room, &pending, accepted.seq)
            .unwrap());
        // A replica that previously stored raw audit rows cannot silently
        // rewrite its history to the new member-safe representation.
        let mut legacy = ocean_store::SqliteRoomStore::open_in_memory().unwrap();
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        legacy
            .provision_room_replica(&room, "Shared", "nodekey:owner", &[bob], now)
            .unwrap();
        for message in &raw {
            legacy
                .ingest_replicated_room_message(&room, "nodekey:owner", message)
                .unwrap();
        }
        assert!(legacy
            .ingest_replicated_room_message(&room, "nodekey:owner", audit)
            .is_err());
        assert_eq!(legacy.transcript(&room, None).unwrap(), raw);
    }

    #[tokio::test]
    async fn explicit_message_cancellation_resolves_accepted_or_rejected_exactly() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let room = RoomKey::new("shared");
        let now = chrono::Utc::now();
        let enrollment = {
            let mut store = state.rooms.lock().unwrap();
            store.create(room.clone(), "Shared", None, now).unwrap();
            store
                .add_participant(
                    &room,
                    RoomParticipant {
                        id: "bob".into(),
                        kind: RoomParticipantKind::Human,
                        display_name: "Bob".into(),
                    },
                    now,
                )
                .unwrap();
            store
                .configure_room_replication(&room, "nodekey:owner", true)
                .unwrap();
            store
                .authority_enroll([2; 32], "nodekey:b", 2, "bob")
                .unwrap()
        };
        let peer = PeerIdentity {
            node_key: "nodekey:b".into(),
            user_id: 2,
            member_id: "bob".into(),
        };
        let req = |id: &str| Submission {
            event_id: id.into(),
            body: "hello".into(),
            expected_member: "bob".into(),
            expected_user_id: 2,
        };
        let accepted = submit_authenticated(
            State(state.clone()),
            Extension(peer.clone()),
            Some(Extension(enrollment.clone())),
            Path("shared".into()),
            Json(req("accepted")),
        )
        .await;
        assert_eq!(accepted.0, StatusCode::OK);
        let cancellation = cancel_authenticated(
            State(state.clone()),
            Extension(peer.clone()),
            Some(Extension(enrollment.clone())),
            Path("shared".into()),
            Json(req("accepted")),
        )
        .await;
        assert_eq!(cancellation.1["message"], accepted.1["message"]);
        let cancelled = cancel_authenticated(
            State(state.clone()),
            Extension(peer.clone()),
            Some(Extension(enrollment.clone())),
            Path("shared".into()),
            Json(req("cancelled")),
        )
        .await;
        assert_eq!(cancelled.1["rejection"]["reason"], "cancelled_by_submitter");
        let retry = submit_authenticated(
            State(state.clone()),
            Extension(peer.clone()),
            Some(Extension(enrollment.clone())),
            Path("shared".into()),
            Json(req("cancelled")),
        )
        .await;
        assert_eq!(retry.0, StatusCode::CONFLICT);
        state
            .rooms
            .lock()
            .unwrap()
            .authority_revoke(&[2; 32])
            .unwrap();
        let revoked = cancel_authenticated(
            State(state),
            Extension(peer),
            Some(Extension(enrollment)),
            Path("shared".into()),
            Json(req("cancelled")),
        )
        .await;
        assert_eq!(revoked.0, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn certificate_generation_is_rechecked_for_ordering_reads_and_writes() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let room = RoomKey::new("shared");
        let now = chrono::Utc::now();
        let enrollment = {
            let mut store = state.rooms.lock().unwrap();
            store.create(room.clone(), "Shared", None, now).unwrap();
            store
                .add_participant(
                    &room,
                    RoomParticipant {
                        id: "bob".into(),
                        kind: RoomParticipantKind::Human,
                        display_name: "Bob".into(),
                    },
                    now,
                )
                .unwrap();
            store
                .configure_room_replication(&room, "nodekey:owner", true)
                .unwrap();
            store
                .authority_enroll([7; 32], "nodekey:bob", 2, "bob")
                .unwrap()
        };
        let peer = PeerIdentity {
            node_key: "nodekey:bob".into(),
            user_id: 2,
            member_id: "bob".into(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (socket, remote) = listener.accept().await.unwrap();
        let closer =
            std::sync::Arc::new(crate::room_tls::ConnectionCloser::capture(&socket).unwrap());
        closer.activate().unwrap();
        let connection = crate::room_tls::RoomConnectionInfo {
            remote,
            certificate: Some(crate::room_tls::CertificatePin::parse(&"07".repeat(32)).unwrap()),
            closer: Some(closer.clone()),
        };
        let read = || {
            transcript_authenticated(
                State(state.clone()),
                Extension(peer.clone()),
                Some(Extension(enrollment.clone())),
                Some(Extension(ConnectInfo(connection.clone()))),
                Path("shared".into()),
                Query(Page { after_seq: None }),
            )
        };
        let response = read().await;
        assert_eq!(response.status(), StatusCode::OK);
        // A response constructed before revocation must not emit its snapshot
        // after a pending deny has been published. The transport retains the
        // authority guard even after the response body is polled or dropped.
        state
            .rooms
            .lock()
            .unwrap()
            .authority_begin_revoke(&[7; 32])
            .unwrap();
        use http_body_util::BodyExt as _;
        assert!(response.into_body().frame().await.is_none());
        closer.finish();
        state
            .rooms
            .lock()
            .unwrap()
            .authority_revoke(&[7; 32])
            .unwrap();
        assert_eq!(read().await.status(), StatusCode::SERVICE_UNAVAILABLE);
        let result = submit_authenticated(
            State(state.clone()),
            Extension(peer),
            Some(Extension(enrollment)),
            Path("shared".into()),
            Json(Submission {
                event_id: "new".into(),
                body: "hello".into(),
                expected_member: "bob".into(),
                expected_user_id: 2,
            }),
        )
        .await;
        assert_eq!(result.0, StatusCode::CONFLICT);
        drop(client);
    }

    #[tokio::test]
    async fn ordering_node_retries_one_message_and_rechecks_membership() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let room = RoomKey::new("shared");
        let now = chrono::Utc::now();
        {
            let mut store = state.rooms.lock().unwrap();
            store.create(room.clone(), "Shared", None, now).unwrap();
            for id in ["alice", "bob"] {
                store
                    .add_participant(
                        &room,
                        RoomParticipant {
                            id: id.into(),
                            kind: RoomParticipantKind::Human,
                            display_name: id.into(),
                        },
                        now,
                    )
                    .unwrap();
            }
            store
                .configure_room_replication(&room, "nodekey:one", true)
                .unwrap();
        }
        let bob = PeerIdentity {
            node_key: "nodekey:two".into(),
            user_id: 2,
            member_id: "bob".into(),
        };
        let make = || Submission {
            event_id: "event-1".into(),
            body: "do work".into(),
            expected_member: "bob".into(),
            expected_user_id: 2,
        };
        let mut wrong = make();
        wrong.expected_member = "alice".into();
        assert_eq!(
            submit(
                State(state.clone()),
                Extension(bob.clone()),
                Path("shared".into()),
                Json(wrong)
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let mut wrong_user = make();
        wrong_user.expected_user_id = 3;
        assert_eq!(
            submit(
                State(state.clone()),
                Extension(bob.clone()),
                Path("shared".into()),
                Json(wrong_user)
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let first = submit(
            State(state.clone()),
            Extension(bob.clone()),
            Path("shared".into()),
            Json(make()),
        )
        .await;
        let again = submit(
            State(state.clone()),
            Extension(bob.clone()),
            Path("shared".into()),
            Json(make()),
        )
        .await;
        assert_eq!(first.0, StatusCode::OK);
        assert_eq!(first.1["message"], again.1["message"]);
        assert_eq!(first.1["message"]["author_id"], "bob");
        let page = transcript(
            State(state.clone()),
            Extension(bob.clone()),
            Path("shared".into()),
            Query(Page { after_seq: None }),
        )
        .await;
        assert_eq!(page.0, StatusCode::OK);
        assert_eq!(page.1["messages"].as_array().unwrap().len(), 3);
        {
            let mut store = state.rooms.lock().unwrap();
            store.remove_participant(&room, "bob", now).unwrap();
        }
        assert_eq!(
            submit(
                State(state.clone()),
                Extension(bob.clone()),
                Path("shared".into()),
                Json(make())
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            transcript(
                State(state),
                Extension(bob),
                Path("shared".into()),
                Query(Page { after_seq: None })
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
    }
}

/// Outbound transport is injectable so retry/order semantics can be tested
/// without a tailnet. Implementations must authenticate the remote node.
#[async_trait::async_trait]
pub(crate) trait OrderingTransport: Send + Sync {
    async fn send(
        &self,
        room: &str,
        event_id: &str,
        body: &str,
        expected_member: &str,
        expected_user_id: u64,
    ) -> anyhow::Result<ocean_core::RoomMessage>;
    async fn fetch(&self, room: &str, after: Option<u64>) -> anyhow::Result<ReplicaPage>;
    async fn cancel_message(
        &self,
        _room: &str,
        _item: &ocean_store::ReplicationPending,
    ) -> anyhow::Result<MessageCancellation> {
        anyhow::bail!("authenticated message cancellation unavailable")
    }
    async fn send_work(
        &self,
        _room: &str,
        _item: &ocean_store::ReplicationWorkPending,
    ) -> anyhow::Result<WorkDelivery> {
        anyhow::bail!("authenticated work transport unavailable")
    }
}

pub(crate) enum MessageCancellation {
    Accepted(ocean_core::RoomMessage),
    Rejected(ocean_store::ReplicationMessageRejection),
}

pub(crate) enum WorkDelivery {
    Accepted(ocean_core::RoomMessage, ocean_store::FactoryJob),
    Rejected(ocean_store::ReplicationRejection),
}

pub(crate) struct ReplicaPage {
    pub name: String,
    pub roster: Vec<ocean_core::RoomParticipant>,
    pub messages: Vec<ocean_core::RoomMessage>,
    pub has_more: bool,
}

/// One bounded retry step. Lost responses are safe: ordering-node submission
/// uses the same durable event ID; outbox removal waits for local log import.
pub(crate) async fn synchronize_once(
    rooms: &crate::persistent_rooms::RoomStoreHandle,
    room: &RoomKey,
    local_node: &str,
    local_member: &str,
    local_user_id: u64,
    ordering_node: &str,
    transport: &dyn OrderingTransport,
) -> anyhow::Result<()> {
    synchronize_once_inner(
        rooms,
        room,
        local_node,
        local_member,
        local_user_id,
        ordering_node,
        transport,
        None,
    )
    .await
}

async fn synchronize_once_inner(
    rooms: &crate::persistent_rooms::RoomStoreHandle,
    room: &RoomKey,
    local_node: &str,
    local_member: &str,
    local_user_id: u64,
    ordering_node: &str,
    transport: &dyn OrderingTransport,
    expected: Option<&ocean_store::AuthorityEnrollment>,
) -> anyhow::Result<()> {
    let pending = crate::persistent_rooms::with_rooms_handle(rooms, |store| {
        store.pending_replica_ordered(room, local_node, local_member, local_user_id)
    })?;
    // Before considering any cached outbox or roster, require a fresh
    // ordering-node response that checks the authenticated member. This is a
    // fail-closed preflight, not a lease: each submission is independently
    // rechecked by the ordering node in its write transaction.
    transport.fetch(room.as_str(), None).await?;
    for item in pending {
        match item {
            ocean_store::ReplicationQueueItem::Work(item) => {
                if item.source_node != local_node
                    || item.author_id != local_member
                    || item.user_id != local_user_id
                {
                    anyhow::bail!("work outbox node or member identity changed");
                }
                let (accepted, job) = match transport.send_work(room.as_str(), &item).await? {
                    WorkDelivery::Accepted(message, job) => (message, job),
                    WorkDelivery::Rejected(rejection) => {
                        if rejection.item != item || rejection.reason != "policy_denied" {
                            anyhow::bail!("ordering node returned a different rejection");
                        }
                        if !crate::persistent_rooms::with_rooms_handle(
                            rooms,
                            |store| match expected {
                                Some(e) => store.reject_replica_work_bound(room, &rejection, e),
                                None => store.reject_replica_work(room, &rejection),
                            },
                        )? {
                            anyhow::bail!("work outbox entry changed");
                        }
                        continue;
                    }
                };
                if accepted.author_id != item.author_id
                    || accepted.body != item.body
                    || accepted.author_kind != ocean_core::RoomParticipantKind::Human
                    || accepted.kind != ocean_core::RoomMessageKind::Message
                    || job.id != item.job_id
                    || job.room_id != room.as_str()
                    || u64::try_from(job.message_seq).ok() != Some(accepted.seq)
                    || job.requested_by != item.author_id
                    || job.prompt != item.body
                    || job.repo != item.repo
                    || job.harness != item.harness
                {
                    anyhow::bail!("ordering node returned a different work submission");
                }
                for _ in 0..32 {
                    let after = crate::persistent_rooms::with_rooms_handle(rooms, |store| {
                        store.room_latest_durable_seq(room)
                    })?;
                    if after.is_some_and(|seq| seq >= accepted.seq) {
                        break;
                    }
                    let page = transport.fetch(room.as_str(), after).await?;
                    crate::persistent_rooms::with_rooms_handle(rooms, |store| match expected {
                        Some(e) => {
                            store.apply_replica_roster_bound(room, ordering_node, &page.roster, e)
                        }
                        None => store.apply_replica_roster(room, ordering_node, &page.roster),
                    })?;
                    if page.messages.is_empty() {
                        break;
                    }
                    for message in page.messages {
                        crate::persistent_rooms::with_rooms_handle(
                            rooms,
                            |store| match expected {
                                Some(e) => store.ingest_replicated_room_message_bound(
                                    room,
                                    ordering_node,
                                    &message,
                                    e,
                                ),
                                None => store.ingest_replicated_room_message(
                                    room,
                                    ordering_node,
                                    &message,
                                ),
                            },
                        )?;
                    }
                }
                if !crate::persistent_rooms::with_rooms_handle(rooms, |store| match expected {
                    Some(e) => store.confirm_replica_work_bound(room, &item, accepted.seq, &job, e),
                    None => store.confirm_replica_work(room, &item, accepted.seq, &job),
                })? {
                    anyhow::bail!("work outbox entry changed");
                }
            }
            ocean_store::ReplicationQueueItem::Message(item) => {
                if item.source_node != local_node
                    || item.author_id != local_member
                    || item.user_id != local_user_id
                {
                    anyhow::bail!("outbox node or member identity changed");
                }
                let accepted = transport
                    .send(
                        room.as_str(),
                        &item.event_id,
                        &item.body,
                        &item.author_id,
                        item.user_id,
                    )
                    .await?;
                if accepted.author_id != item.author_id
                    || accepted.body != item.body
                    || accepted.author_kind != ocean_core::RoomParticipantKind::Human
                    || accepted.kind != ocean_core::RoomMessageKind::Message
                {
                    anyhow::bail!("ordering node returned a different submission");
                }
                for _ in 0..32 {
                    let after = crate::persistent_rooms::with_rooms_handle(rooms, |store| {
                        store.room_latest_durable_seq(room)
                    })?;
                    if after.is_some_and(|seq| seq >= accepted.seq) {
                        break;
                    }
                    let page = transport.fetch(room.as_str(), after).await?;
                    crate::persistent_rooms::with_rooms_handle(rooms, |store| match expected {
                        Some(e) => {
                            store.apply_replica_roster_bound(room, ordering_node, &page.roster, e)
                        }
                        None => store.apply_replica_roster(room, ordering_node, &page.roster),
                    })?;
                    let messages = page.messages;
                    if messages.is_empty() {
                        break;
                    }
                    for message in messages {
                        crate::persistent_rooms::with_rooms_handle(
                            rooms,
                            |store| match expected {
                                Some(e) => store.ingest_replicated_room_message_bound(
                                    room,
                                    ordering_node,
                                    &message,
                                    e,
                                ),
                                None => store.ingest_replicated_room_message(
                                    room,
                                    ordering_node,
                                    &message,
                                ),
                            },
                        )?;
                    }
                }
                let confirmed =
                    crate::persistent_rooms::with_rooms_handle(rooms, |store| match expected {
                        Some(e) => {
                            store.confirm_replica_message_bound(room, &item, accepted.seq, e)
                        }
                        None => store.confirm_replica_message(room, &item, accepted.seq),
                    })?;
                if !confirmed {
                    anyhow::bail!("replica outbox entry changed");
                }
            }
        }
    }
    // Pull remote work even when this node did not submit anything.
    let mut caught_up = false;
    for _ in 0..32 {
        let after = crate::persistent_rooms::with_rooms_handle(rooms, |store| {
            store.room_latest_durable_seq(room)
        })?;
        let page = transport.fetch(room.as_str(), after).await?;
        crate::persistent_rooms::with_rooms_handle(rooms, |store| match expected {
            Some(e) => store.apply_replica_roster_bound(room, ordering_node, &page.roster, e),
            None => store.apply_replica_roster(room, ordering_node, &page.roster),
        })?;
        let has_more = page.has_more;
        let messages = page.messages;
        if messages.is_empty() && has_more {
            anyhow::bail!("invalid empty ordering page");
        }
        for message in messages {
            crate::persistent_rooms::with_rooms_handle(rooms, |store| match expected {
                Some(e) => {
                    store.ingest_replicated_room_message_bound(room, ordering_node, &message, e)
                }
                None => store.ingest_replicated_room_message(room, ordering_node, &message),
            })?;
        }
        if !has_more {
            caught_up = true;
            break;
        }
    }
    if !caught_up {
        anyhow::bail!("replica import requires another page");
    }
    Ok(())
}

/// Fence visible replica state throughout a complete bounded import. The hold
/// is durable before readers are drained, and remains after every failure or
/// restart. A stale worker cannot clear a newer generation's hold.
async fn synchronize_guarded(
    rooms: &crate::persistent_rooms::RoomStoreHandle,
    fence: &crate::room_permit::AuthorityFence,
    room: &RoomKey,
    local_node: &str,
    local_member: &str,
    local_user_id: u64,
    ordering_node: &str,
    transport: &dyn OrderingTransport,
    expected: Option<&ocean_store::AuthorityEnrollment>,
) -> anyhow::Result<()> {
    let generation = crate::persistent_rooms::with_rooms_handle(rooms, |store| match expected {
        Some(e) => store.begin_replica_import_bound(room, e),
        None => store.begin_replica_import(room),
    })?;
    fence.revoke_all(|| Ok(())).await?;
    synchronize_once_inner(
        rooms,
        room,
        local_node,
        local_member,
        local_user_id,
        ordering_node,
        transport,
        expected,
    )
    .await?;
    fence
        .revoke_all(|| {
            let finished =
                crate::persistent_rooms::with_rooms_handle(rooms, |store| match expected {
                    Some(e) => store.finish_replica_import_bound(room, generation, e),
                    None => store.finish_replica_import(room, generation),
                })?;
            anyhow::ensure!(finished, "replica import generation changed");
            Ok(())
        })
        .await?;
    Ok(())
}

async fn hold_replica_import(
    rooms: &crate::persistent_rooms::RoomStoreHandle,
    fence: &crate::room_permit::AuthorityFence,
    room: &RoomKey,
) -> anyhow::Result<i64> {
    let generation = crate::persistent_rooms::with_rooms_handle(rooms, |store| {
        store.begin_replica_import(room)
    })?;
    fence.revoke_all(|| Ok(())).await?;
    Ok(generation)
}

async fn fetch_or_hold(
    transport: &dyn OrderingTransport,
    rooms: &crate::persistent_rooms::RoomStoreHandle,
    fence: &crate::room_permit::AuthorityFence,
    room: &RoomKey,
    after: Option<u64>,
    existing_replica: bool,
    drained_failure: &mut Option<i64>,
) -> anyhow::Result<ReplicaPage> {
    match transport.fetch(room.as_str(), after).await {
        Ok(page) => Ok(page),
        Err(error) => {
            if existing_replica {
                ensure_failure_hold(rooms, fence, room, drained_failure).await?;
            }
            Err(error)
        }
    }
}

async fn ensure_failure_hold(
    rooms: &crate::persistent_rooms::RoomStoreHandle,
    fence: &crate::room_permit::AuthorityFence,
    room: &RoomKey,
    drained_failure: &mut Option<i64>,
) -> anyhow::Result<()> {
    let current = crate::persistent_rooms::with_rooms_handle(rooms, |store| {
        store.active_replica_import_generation(room)
    })?;
    if current.is_some() && current == *drained_failure {
        return Ok(());
    }
    *drained_failure = Some(hold_replica_import(rooms, fence, room).await?);
    Ok(())
}

fn replica_sync_is_noop(
    held: bool,
    pending: bool,
    local: &[ocean_core::RoomParticipant],
    page: &ReplicaPage,
) -> bool {
    if held || pending || page.has_more || !page.messages.is_empty() {
        return false;
    }
    let humans = |members: &[ocean_core::RoomParticipant]| {
        let mut people: Vec<_> = members
            .iter()
            .filter(|p| p.kind == ocean_core::RoomParticipantKind::Human)
            .cloned()
            .collect();
        people.sort_by(|a, b| a.id.cmp(&b.id));
        people
    };
    humans(local) == humans(&page.roster)
}

/// One TCP connection per request, authenticated after connect and before any
/// request bytes are sent. No proxy, redirects, pooling or hostnames.
pub(crate) struct TailnetHttpTransport {
    pub address: std::net::SocketAddr,
    pub ordering_node: String,
    pub provider: std::sync::Arc<dyn crate::tailnet::PeerProvider>,
    pub tls: Option<ReplicaTls>,
}
pub(crate) struct ReplicaTls {
    pub tls: crate::room_tls::RoomTls,
    pub server_name: String,
    pub rooms: crate::persistent_rooms::RoomStoreHandle,
}
trait AsyncRoomIo: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> AsyncRoomIo for T {}
impl TailnetHttpTransport {
    fn is_tailnet_address(&self) -> bool {
        match self.address.ip() {
            std::net::IpAddr::V4(ip) => {
                let o = ip.octets();
                o[0] == 100 && (64..=127).contains(&o[1])
            }
            std::net::IpAddr::V6(ip) => {
                let s = ip.segments();
                s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
            }
        }
    }
    fn endpoint(&self, room: &str, action: &str) -> anyhow::Result<reqwest::Url> {
        if !self.is_tailnet_address() || self.address.port() == 0 {
            anyhow::bail!("invalid tailnet address");
        }
        let mut url = reqwest::Url::parse(&format!("http://{}/", self.address))?;
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid ordering address"))?
            .extend(["v1", "rooms", "persistent", room, "replication", action]);
        Ok(url)
    }

    /// Direct, single-use mTLS connection for an ordering authority stream.
    /// Callers must capture and enforce their deadline before calling this.
    pub(crate) async fn connect_live_tls(
        &self,
    ) -> anyhow::Result<(
        tokio_rustls::client::TlsStream<tokio::net::TcpStream>,
        ocean_store::AuthorityEnrollment,
    )> {
        if self.address.port() == 0
            || (!self.is_tailnet_address() && !(cfg!(test) && self.address.ip().is_loopback()))
        {
            anyhow::bail!("invalid tailnet address");
        }
        let tls = self
            .tls
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("ordering TLS unavailable"))?;
        let expected = crate::persistent_rooms::with_rooms_handle(&tls.rooms, |store| {
            store.authority_lookup_node(&self.ordering_node)
        })?
        .ok_or_else(|| anyhow::anyhow!("ordering node is not enrolled"))?;
        let socket = tokio::net::TcpStream::connect(self.address).await?;
        if socket.peer_addr()? != self.address {
            anyhow::bail!("ordering peer address mismatch");
        }
        let hex: String = expected
            .certificate_sha256
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let pin = crate::room_tls::CertificatePin::parse(&hex)?;
        let connected = tls
            .tls
            .connect(socket, tls.server_name.clone(), &pin)
            .await?;
        let current = crate::persistent_rooms::with_rooms_handle(&tls.rooms, |store| {
            store.authority_lookup_node(&self.ordering_node)
        })?;
        if current.as_ref() != Some(&expected) {
            anyhow::bail!("ordering enrollment changed during handshake");
        }
        Ok((connected, expected))
    }
    async fn request<T: serde::de::DeserializeOwned>(
        &self,
        method: hyper::Method,
        url: reqwest::Url,
        body: Vec<u8>,
    ) -> anyhow::Result<T> {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let mut enrollment = None;
            let stream: Box<dyn AsyncRoomIo> = if self.tls.is_some() {
                let (connected, expected) = self.connect_live_tls().await?;
                enrollment = Some(expected);
                Box::new(connected)
            } else {
                let socket = tokio::net::TcpStream::connect(self.address).await?;
                let peer = socket.peer_addr()?;
                if peer != self.address {
                    anyhow::bail!("ordering peer address mismatch");
                }
                let observed = self.provider.identify(peer).await?;
                if observed.node_key != self.ordering_node
                    || !self.provider.verifies_connection_binding()
                {
                    anyhow::bail!("ordering connection identity unavailable");
                }
                Box::new(socket)
            };
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream)).await?;
            let driver = AbortOnDrop(tokio::spawn(async move { connection.await }));
            let path = match url.query() {
                Some(query) => format!("{}?{}", url.path(), query),
                None => url.path().to_owned(),
            };
            let request = hyper::Request::builder()
                .method(method)
                .uri(path)
                .header(hyper::header::HOST, self.address.to_string())
                .header(hyper::header::CONTENT_TYPE, "application/json")
                .header(hyper::header::CONNECTION, "close")
                .body(http_body_util::Full::new(hyper::body::Bytes::from(body)))?;
            let result = async {
                let response = sender.send_request(request).await?;
                if !response.status().is_success() {
                    anyhow::bail!("ordering request rejected: {}", response.status());
                }
                bounded_json(response, MAX_REPLICATION_RESPONSE_BYTES).await
            }
            .await;
            // Dropping the send handle closes the one-use connection. Abort the
            // driver on early failure too; never leave detached network work.
            drop(sender);
            drop(driver);
            let result = result?;
            if let (Some(tls), Some(expected)) = (&self.tls, enrollment) {
                let current = crate::persistent_rooms::with_rooms_handle(&tls.rooms, |store| {
                    store.authority_lookup_node(&self.ordering_node)
                })?;
                if current.as_ref() != Some(&expected) {
                    anyhow::bail!("ordering enrollment changed during request");
                }
            }
            Ok(result)
        })
        .await
        .map_err(|_| anyhow::anyhow!("ordering request timed out"))?
    }
}

struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);
impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

// Bound network memory even when the server omits Content-Length or lies about
// it. Larger legacy transcript pages fail closed instead of exhausting the
// replica; they require an operator-visible recovery path.
const MAX_REPLICATION_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

async fn bounded_json<T: serde::de::DeserializeOwned>(
    response: hyper::Response<hyper::body::Incoming>,
    limit: usize,
) -> anyhow::Result<T> {
    use http_body_util::BodyExt;
    if response
        .headers()
        .get(hyper::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length > limit as u64)
    {
        anyhow::bail!("replication response exceeds size limit");
    }
    let mut incoming = response.into_body();
    let mut body = Vec::new();
    while let Some(frame) = incoming.frame().await {
        if let Ok(chunk) = frame?.into_data() {
            if chunk.len() > limit.saturating_sub(body.len()) {
                anyhow::bail!("replication response exceeds size limit");
            }
            body.extend_from_slice(&chunk);
        }
    }
    Ok(serde_json::from_slice(&body)?)
}

#[async_trait::async_trait]
impl OrderingTransport for TailnetHttpTransport {
    async fn cancel_message(
        &self,
        room: &str,
        item: &ocean_store::ReplicationPending,
    ) -> anyhow::Result<MessageCancellation> {
        #[derive(Deserialize)]
        struct Reply {
            ok: bool,
            message: Option<ocean_core::RoomMessage>,
            rejection: Option<ocean_store::ReplicationMessageRejection>,
        }
        let url = self.endpoint(room, "cancel")?;
        let body = serde_json::to_vec(
            &json!({"event_id":item.event_id,"body":item.body,"expected_member":item.author_id,"expected_user_id":item.user_id}),
        )?;
        let reply: Reply = self.request(hyper::Method::POST, url, body).await?;
        match (reply.ok, reply.message, reply.rejection) {
            (true, Some(message), None)
                if message.author_id == item.author_id
                    && message.body == item.body
                    && message.author_kind == ocean_core::RoomParticipantKind::Human
                    && message.kind == ocean_core::RoomMessageKind::Message =>
            {
                Ok(MessageCancellation::Accepted(message))
            }
            (false, None, Some(rejection))
                if rejection.item == *item && rejection.reason == "cancelled_by_submitter" =>
            {
                Ok(MessageCancellation::Rejected(rejection))
            }
            _ => anyhow::bail!("invalid ordering cancellation reply"),
        }
    }
    async fn send_work(
        &self,
        room: &str,
        item: &ocean_store::ReplicationWorkPending,
    ) -> anyhow::Result<WorkDelivery> {
        #[derive(Deserialize)]
        struct Reply {
            ok: bool,
            message: Option<ocean_core::RoomMessage>,
            job: Option<ocean_store::FactoryJob>,
            rejection: Option<ocean_store::ReplicationRejection>,
        }
        let mut url = self.endpoint(room, "submit")?;
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid ordering address"))?
            .clear()
            .extend(["v1", "rooms", "persistent", room, "work"]);
        let body = serde_json::to_vec(&json!({"event_id":item.event_id,"job_id":item.job_id,
            "body":item.body,"repo":item.repo,"harness":item.harness,"expected_member":item.author_id,"expected_user_id":item.user_id}))?;
        let reply: Reply = self.request(hyper::Method::POST, url, body).await?;
        match (reply.ok, reply.message, reply.job, reply.rejection) {
            (true, Some(message), Some(job), None) => Ok(WorkDelivery::Accepted(message, job)),
            (false, None, None, Some(rejection)) => Ok(WorkDelivery::Rejected(rejection)),
            _ => anyhow::bail!("invalid ordering work reply"),
        }
    }
    async fn send(
        &self,
        room: &str,
        event_id: &str,
        body: &str,
        expected_member: &str,
        expected_user_id: u64,
    ) -> anyhow::Result<ocean_core::RoomMessage> {
        #[derive(Deserialize)]
        struct Reply {
            ok: bool,
            message: ocean_core::RoomMessage,
        }
        let url = self.endpoint(room, "submit")?;
        let response: Reply = self
            .request(
                hyper::Method::POST,
                url,
                serde_json::to_vec(
                    &json!({"event_id":event_id,"body":body,"expected_member":expected_member,"expected_user_id":expected_user_id}),
                )?,
            )
            .await?;
        if !response.ok {
            anyhow::bail!("ordering node rejected submission");
        }
        Ok(response.message)
    }
    async fn fetch(&self, room: &str, after: Option<u64>) -> anyhow::Result<ReplicaPage> {
        #[derive(Deserialize)]
        struct Reply {
            ok: bool,
            name: String,
            roster: Vec<ocean_core::RoomParticipant>,
            messages: Vec<ocean_core::RoomMessage>,
            has_more: bool,
        }
        let mut url = self.endpoint(room, "transcript")?;
        if let Some(seq) = after {
            url.query_pairs_mut()
                .append_pair("after_seq", &seq.to_string());
        }
        let response: Reply = self.request(hyper::Method::GET, url, Vec::new()).await?;
        if !response.ok || response.messages.len() > 128 {
            anyhow::bail!("invalid ordering transcript page");
        }
        Ok(ReplicaPage {
            name: response.name,
            roster: response.roster,
            messages: response.messages,
            has_more: response.has_more,
        })
    }
}

/// Explicit local configuration only; the remote peer never chooses a room or
/// a trusted ordering key on this daemon. Revoked/unavailable peers fail closed.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplicaConfig {
    #[serde(default)]
    ordering_rooms: Vec<String>,
    #[serde(default)]
    rooms: Vec<ReplicaTarget>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplicaTarget {
    key: String,
    ordering_node: String,
    address: std::net::SocketAddr,
    #[serde(default)]
    tls_server_name: Option<String>,
}

/// Load the operator-selected direct mTLS target for a replica client read.
/// The request supplies only a room key; it can never select a remote host,
/// ordering identity, TLS server name, or trust material.
pub(crate) fn configured_client_transport(
    config_dir: &std::path::Path,
    rooms: crate::persistent_rooms::RoomStoreHandle,
    room: &RoomKey,
) -> anyhow::Result<TailnetHttpTransport> {
    use std::io::Read as _;
    let file = std::fs::File::open(config_dir.join("room-replicas.toml"))?;
    let mut bytes = Vec::new();
    file.take(64 * 1024 + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() <= 64 * 1024, "replica configuration too large");
    let config: ReplicaConfig = toml::from_str(std::str::from_utf8(&bytes)?)?;
    anyhow::ensure!(
        config.ordering_rooms.len() + config.rooms.len() <= 128,
        "too many replica targets"
    );
    let mut keys = std::collections::HashSet::new();
    anyhow::ensure!(
        config
            .ordering_rooms
            .iter()
            .all(|key| !key.is_empty() && key.trim() == key && keys.insert(key.as_str()))
            && config.rooms.iter().all(|target| !target.key.is_empty()
                && target.key.trim() == target.key
                && keys.insert(target.key.as_str())),
        "invalid or duplicate replica targets"
    );
    drop(keys);
    let target = config
        .rooms
        .into_iter()
        .find(|target| target.key == room.as_str())
        .ok_or_else(|| anyhow::anyhow!("replica target unavailable"))?;
    anyhow::ensure!(
        target.ordering_node.starts_with("nodekey:"),
        "invalid ordering node"
    );
    let configured = crate::persistent_rooms::with_rooms_handle(&rooms, |store| {
        store.room_replication_config(room)
    })?;
    anyhow::ensure!(
        configured == Some((target.ordering_node.clone(), false)),
        "replica target does not match durable ordering node"
    );
    let server_name = target
        .tls_server_name
        .filter(|name| !name.is_empty() && name.trim() == name)
        .ok_or_else(|| anyhow::anyhow!("replica TLS server name unavailable"))?;
    let tls_dir = std::env::var_os("OCEAN_ROOM_TLS_DIR")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("replica TLS unavailable"))?;
    let tls = crate::room_tls::RoomTls::load(
        &tls_dir.join("ca.pem"),
        &tls_dir.join("node.pem"),
        &tls_dir.join("node.key"),
    )?;
    Ok(TailnetHttpTransport {
        address: target.address,
        ordering_node: target.ordering_node,
        provider: std::sync::Arc::new(crate::tailnet::TailscaleLocalApi::from_config()),
        tls: Some(ReplicaTls {
            tls,
            server_name,
            rooms,
        }),
    })
}

pub(crate) fn start_replica_sync(
    config_dir: &std::path::Path,
    rooms: crate::persistent_rooms::RoomStoreHandle,
    shutdown: tokio_util::sync::CancellationToken,
    fence: std::sync::Arc<crate::room_permit::AuthorityFence>,
) {
    let path = config_dir.join("room-replicas.toml");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(config) = toml::from_str::<ReplicaConfig>(&raw) else {
        tracing::error!("invalid room replica configuration; synchronization disabled");
        return;
    };
    let mut configured_rooms = std::collections::HashSet::new();
    if config.ordering_rooms.len() + config.rooms.len() > 128
        || config
            .ordering_rooms
            .iter()
            .any(|key| !configured_rooms.insert(key.as_str()))
        || config
            .rooms
            .iter()
            .any(|target| !configured_rooms.insert(target.key.as_str()))
    {
        tracing::error!("duplicate or excessive room replica targets; synchronization disabled");
        return;
    }
    for key in config.ordering_rooms {
        if key.trim().is_empty() || key.trim() != key {
            tracing::error!("invalid ordering room; configuration ignored");
            continue;
        }
        let rooms = rooms.clone();
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            let provider = crate::tailnet::TailscaleLocalApi::from_config();
            use crate::tailnet::PeerProvider as _;
            let room = RoomKey::new(key);
            loop {
                let configured = async {
                    let local = provider.identify("127.0.0.1:0".parse()?).await?;
                    crate::persistent_rooms::with_rooms_handle(&rooms, |store| {
                        store.configure_room_replication(&room, &local.node_key, true)
                    })?;
                    anyhow::Ok(())
                }
                .await;
                if configured.is_ok() {
                    break;
                }
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
                }
            }
        });
    }
    for target in config.rooms {
        if target.key.trim().is_empty()
            || target.key.trim() != target.key
            || !target.ordering_node.starts_with("nodekey:")
        {
            tracing::error!("invalid room replica target; synchronization disabled");
            continue;
        }
        let rooms = rooms.clone();
        let shutdown = shutdown.clone();
        let fence = fence.clone();
        let config_dir = config_dir.to_path_buf();
        tokio::spawn(async move {
            let provider: std::sync::Arc<dyn crate::tailnet::PeerProvider> =
                std::sync::Arc::new(crate::tailnet::TailscaleLocalApi::from_config());
            let tls = match (
                std::env::var_os("OCEAN_ROOM_TLS_DIR"),
                target.tls_server_name,
            ) {
                (Some(dir), Some(server_name)) if !server_name.trim().is_empty() => {
                    let dir = std::path::PathBuf::from(dir);
                    match crate::room_tls::RoomTls::load(
                        &dir.join("ca.pem"),
                        &dir.join("node.pem"),
                        &dir.join("node.key"),
                    ) {
                        Ok(tls) => Some(ReplicaTls {
                            tls,
                            server_name,
                            rooms: rooms.clone(),
                        }),
                        Err(_) => {
                            tracing::error!(
                                "invalid replica TLS credentials; synchronization disabled"
                            );
                            return;
                        }
                    }
                }
                (None, None) => None,
                _ => {
                    tracing::error!("replica TLS requires credentials and a server name; synchronization disabled");
                    return;
                }
            };
            let transport = TailnetHttpTransport {
                address: target.address,
                ordering_node: target.ordering_node.clone(),
                provider: provider.clone(),
                tls,
            };
            let auth = crate::tailnet::RoomAuth::from_config(&config_dir, rooms.clone());
            let room = RoomKey::new(&target.key);
            let mut drained_failure = None;
            loop {
                let step = async {
                    let local = match auth.resolve("127.0.0.1:0".parse()?).await {
                        Some(local) => local,
                        None => {
                            let exists =
                                crate::persistent_rooms::with_rooms_handle(&rooms, |store| {
                                    store.room_replication_config(&room)
                                })?
                                .is_some_and(|(_, ordering)| !ordering);
                            if exists {
                                ensure_failure_hold(&rooms, &fence, &room, &mut drained_failure)
                                    .await?;
                            }
                            anyhow::bail!("local node/member enrollment unavailable");
                        }
                    };
                    if local.node_key == target.ordering_node {
                        anyhow::bail!("self ordering peer");
                    }
                    let local_snapshot =
                        crate::persistent_rooms::with_rooms_handle(&rooms, |store| {
                            match store.room_replication_config(&room)? {
                                None => Ok(None),
                                Some((node, false)) if node == target.ordering_node => Ok(Some((
                                    store.room_latest_durable_seq(&room)?,
                                    store.replica_import_held(&room)?,
                                    store.replica_has_pending(&room)?,
                                    store.room_participants(&room)?,
                                    store.authority_lookup_node(&target.ordering_node)?,
                                ))),
                                Some(_) => Err(ocean_store::RoomStoreError::Encode(
                                    "unexpected replica configuration".into(),
                                )),
                            }
                        })?;
                    // Bind every later replica write to the enrollment observed
                    // before the authenticated response, not a later lookup.
                    let expected_ordering =
                        match crate::persistent_rooms::with_rooms_handle(&rooms, |store| {
                            store.authority_lookup_node(&target.ordering_node)
                        })? {
                            Some(expected) => expected,
                            None => {
                                if local_snapshot.is_some() {
                                    ensure_failure_hold(
                                        &rooms,
                                        &fence,
                                        &room,
                                        &mut drained_failure,
                                    )
                                    .await?;
                                }
                                anyhow::bail!("ordering enrollment unavailable");
                            }
                        };
                    // The fresh fetch rechecks membership even on no-op polls.
                    let page = fetch_or_hold(
                        &transport,
                        &rooms,
                        &fence,
                        &room,
                        local_snapshot.as_ref().and_then(|v| v.0),
                        local_snapshot.is_some(),
                        &mut drained_failure,
                    )
                    .await?;
                    if let Some((after, held, pending, ref roster, _)) = local_snapshot {
                        if replica_sync_is_noop(held, pending, roster, &page)
                            && crate::persistent_rooms::with_rooms_handle(&rooms, |store| {
                                store.replica_noop_matches(
                                    &room,
                                    &target.ordering_node,
                                    after,
                                    &page.roster,
                                    &expected_ordering,
                                )
                            })?
                        {
                            drained_failure = None;
                            return anyhow::Ok(());
                        }
                    }
                    let humans: Vec<_> = page
                        .roster
                        .iter()
                        .filter(|p| p.kind == ocean_core::RoomParticipantKind::Human)
                        .cloned()
                        .collect();
                    crate::persistent_rooms::with_rooms_handle(&rooms, |store| {
                        if store.room_replication_config(&room)?.is_none() {
                            store.provision_room_replica_bound(
                                &room,
                                &page.name,
                                &target.ordering_node,
                                &humans,
                                chrono::Utc::now(),
                                &expected_ordering,
                            )?;
                        }
                        Ok::<(), ocean_store::RoomStoreError>(())
                    })?;
                    let result = synchronize_guarded(
                        &rooms,
                        &fence,
                        &room,
                        &local.node_key,
                        &local.member_id,
                        local.user_id,
                        &target.ordering_node,
                        &transport,
                        Some(&expected_ordering),
                    )
                    .await;
                    drained_failure = None;
                    result
                };
                if step.await.is_err() {
                    tracing::warn!(room = %room.as_str(), "room replica synchronization failed");
                }
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
                }
            }
        });
    }
}

#[cfg(test)]
mod sync_tests {
    use super::*;
    use ocean_core::{RoomMessage, RoomParticipant, RoomParticipantKind};
    use ocean_store::RoomStore;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };

    struct ConnectionProbe {
        accepted: Arc<tokio::sync::Notify>,
        bound: bool,
    }
    #[async_trait::async_trait]
    impl crate::tailnet::PeerProvider for ConnectionProbe {
        async fn identify(
            &self,
            _: std::net::SocketAddr,
        ) -> anyhow::Result<crate::tailnet::ObservedPeer> {
            self.accepted.notified().await;
            Ok(crate::tailnet::ObservedPeer {
                node_key: "nodekey:one".into(),
                user_id: 1,
            })
        }
        fn verifies_connection_binding(&self) -> bool {
            self.bound
        }
    }

    #[tokio::test]
    async fn outbound_whois_follows_connect_and_unbound_identity_sends_no_http() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for bound in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let accepted = Arc::new(tokio::sync::Notify::new());
            let signal = accepted.clone();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                signal.notify_one();
                let mut bytes = [0; 1024];
                let n = socket.read(&mut bytes).await.unwrap();
                if bound {
                    assert!(n > 0);
                    socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\n{\"x\":1}")
                        .await
                        .unwrap();
                } else {
                    assert_eq!(n, 0);
                }
            });
            let transport = TailnetHttpTransport {
                address,
                ordering_node: "nodekey:one".into(),
                provider: Arc::new(ConnectionProbe { accepted, bound }),
                tls: None,
            };
            let url = format!("http://{address}/").parse().unwrap();
            let result: anyhow::Result<Value> =
                transport.request(hyper::Method::GET, url, Vec::new()).await;
            assert_eq!(result.is_ok(), bound);
            server.await.unwrap();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn outbound_tls_requires_current_enrollment_and_rechecks_after_reply() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (_dir, alice, bob, _alice_pin, bob_pin) = crate::room_tls::tests::fixture();
        for mode in ["valid", "wrong_pin", "revoked"] {
            let rooms = Arc::new(Mutex::new(
                ocean_store::SqliteRoomStore::open_in_memory().unwrap(),
            ));
            let pin = if mode == "wrong_pin" {
                [0u8; 32]
            } else {
                *bob_pin.as_bytes()
            };
            rooms
                .lock()
                .unwrap()
                .authority_enroll(pin, "nodekey:one", 1, "alice")
                .unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server_tls = bob.clone();
            let server_rooms = rooms.clone();
            let server = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                if let Ok((mut stream, _)) = server_tls.accept(socket).await {
                    let mut bytes = [0; 1024];
                    let n = stream.read(&mut bytes).await.unwrap_or(0);
                    if mode == "wrong_pin" {
                        assert_eq!(n, 0, "no HTTP may precede pin verification");
                    } else {
                        assert!(n > 0);
                        if mode == "revoked" {
                            server_rooms.lock().unwrap().authority_revoke(&pin).unwrap();
                        }
                        stream
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\n{\"x\":1}")
                            .await
                            .unwrap();
                    }
                }
            });
            let transport = TailnetHttpTransport {
                address,
                ordering_node: "nodekey:one".into(),
                provider: Arc::new(ConnectionProbe {
                    accepted: Arc::new(tokio::sync::Notify::new()),
                    bound: false,
                }),
                tls: Some(ReplicaTls {
                    tls: alice.clone(),
                    server_name: "ocean-room.test".into(),
                    rooms,
                }),
            };
            let url = format!("http://{address}/").parse().unwrap();
            let response: anyhow::Result<Value> =
                transport.request(hyper::Method::GET, url, Vec::new()).await;
            assert_eq!(response.is_ok(), mode == "valid", "{mode}");
            server.await.unwrap();
        }
    }

    struct FakeTransport {
        owner: Arc<Mutex<ocean_store::SqliteRoomStore>>,
        lose_first_response: AtomicBool,
        corrupt_work_receipt: AtomicBool,
        member: String,
    }
    #[async_trait::async_trait]
    impl OrderingTransport for FakeTransport {
        async fn send_work(
            &self,
            room: &str,
            item: &ocean_store::ReplicationWorkPending,
        ) -> anyhow::Result<WorkDelivery> {
            anyhow::ensure!(
                item.author_id == self.member && item.user_id == 2,
                "principal changed"
            );
            let mut result = self.owner.lock().unwrap().submit_factory_message(
                &RoomKey::new(room),
                "node-b",
                &self.member,
                item.user_id,
                &item.event_id,
                &item.body,
                &item.job_id,
                &item.repo,
                &item.harness,
                chrono::Utc::now(),
            )?;
            if self.lose_first_response.swap(false, Ordering::SeqCst) {
                anyhow::bail!("lost response after commit");
            }
            if self.corrupt_work_receipt.load(Ordering::SeqCst) {
                result.1.repo = "unexpected/repo".into();
            }
            Ok(WorkDelivery::Accepted(result.0, result.1))
        }
        async fn send(
            &self,
            room: &str,
            event_id: &str,
            body: &str,
            expected_member: &str,
            expected_user_id: u64,
        ) -> anyhow::Result<RoomMessage> {
            anyhow::ensure!(
                expected_member == self.member && expected_user_id == 2,
                "principal changed"
            );
            let msg = self.owner.lock().unwrap().submit_replicated_human_message(
                &RoomKey::new(room),
                "node-b",
                &self.member,
                expected_user_id,
                event_id,
                body,
                chrono::Utc::now(),
            )?;
            if self.lose_first_response.swap(false, Ordering::SeqCst) {
                anyhow::bail!("lost response after commit");
            }
            Ok(msg)
        }
        async fn fetch(&self, room: &str, after: Option<u64>) -> anyhow::Result<ReplicaPage> {
            let mut owner = self.owner.lock().unwrap();
            let (name, roster, page) =
                owner.authorized_replication_snapshot(&RoomKey::new(room), &self.member, after)?;
            Ok(ReplicaPage {
                name,
                roster,
                messages: page.messages,
                has_more: page.has_more,
            })
        }
    }

    struct RejectionTransport(Arc<Mutex<ocean_store::SqliteRoomStore>>);

    struct IncompletePageTransport;
    struct RevokingTransport {
        owner: Arc<Mutex<ocean_store::SqliteRoomStore>>,
        replica: Arc<Mutex<ocean_store::SqliteRoomStore>>,
        revoke_once: AtomicBool,
    }
    #[async_trait::async_trait]
    impl OrderingTransport for RevokingTransport {
        async fn send(
            &self,
            _room: &str,
            _event: &str,
            _body: &str,
            _member: &str,
            _user: u64,
        ) -> anyhow::Result<RoomMessage> {
            anyhow::bail!("unexpected send")
        }
        async fn fetch(&self, room: &str, after: Option<u64>) -> anyhow::Result<ReplicaPage> {
            let (name, roster, page) = self.owner.lock().unwrap().authorized_replication_snapshot(
                &RoomKey::new(room),
                "bob",
                after,
            )?;
            if self.revoke_once.swap(false, Ordering::SeqCst) {
                self.replica.lock().unwrap().authority_revoke(&[1; 32])?;
            }
            Ok(ReplicaPage {
                name,
                roster,
                messages: page.messages,
                has_more: page.has_more,
            })
        }
    }

    #[tokio::test]
    async fn verified_response_cannot_commit_after_ordering_enrollment_revoked() {
        let room = RoomKey::new("shared");
        let now = chrono::Utc::now();
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let mut owner = ocean_store::SqliteRoomStore::open_in_memory().unwrap();
        owner.create(room.clone(), "Shared", None, now).unwrap();
        owner.add_participant(&room, bob.clone(), now).unwrap();
        owner
            .configure_room_replication(&room, "nodekey:owner", true)
            .unwrap();
        let mut replica = ocean_store::SqliteRoomStore::open_in_memory().unwrap();
        let ordering = replica
            .authority_enroll([1; 32], "nodekey:owner", 1, "alice")
            .unwrap();
        replica
            .provision_room_replica_bound(&room, "Shared", "nodekey:owner", &[bob], now, &ordering)
            .unwrap();
        let replica = Arc::new(Mutex::new(replica));
        let transport = RevokingTransport {
            owner: Arc::new(Mutex::new(owner)),
            replica: replica.clone(),
            revoke_once: AtomicBool::new(true),
        };
        let fence = crate::room_permit::AuthorityFence::for_test();
        assert!(synchronize_guarded(
            &replica,
            &fence,
            &room,
            "node-b",
            "bob",
            2,
            "nodekey:owner",
            &transport,
            Some(&ordering)
        )
        .await
        .is_err());
        assert!(replica
            .lock()
            .unwrap()
            .transcript(&room, None)
            .unwrap()
            .is_empty());
        assert!(replica.lock().unwrap().replica_import_held(&room).unwrap());
    }
    struct OfflineTransport;
    #[async_trait::async_trait]
    impl OrderingTransport for OfflineTransport {
        async fn send(
            &self,
            _room: &str,
            _event: &str,
            _body: &str,
            _member: &str,
            _user: u64,
        ) -> anyhow::Result<RoomMessage> {
            anyhow::bail!("offline")
        }
        async fn fetch(&self, _room: &str, _after: Option<u64>) -> anyhow::Result<ReplicaPage> {
            anyhow::bail!("offline")
        }
    }

    #[test]
    fn unchanged_complete_snapshot_does_not_require_an_import_fence() {
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let page = ReplicaPage {
            name: "Shared".into(),
            roster: vec![bob.clone()],
            messages: vec![],
            has_more: false,
        };
        assert!(replica_sync_is_noop(false, false, &[bob.clone()], &page));
        assert!(!replica_sync_is_noop(true, false, &[bob.clone()], &page));
        assert!(!replica_sync_is_noop(false, true, &[bob.clone()], &page));
        let mut changed = bob.clone();
        changed.display_name = "New name".into();
        assert!(!replica_sync_is_noop(false, false, &[changed], &page));
        let incomplete = ReplicaPage {
            has_more: true,
            ..page
        };
        assert!(!replica_sync_is_noop(false, false, &[bob], &incomplete));
    }
    #[async_trait::async_trait]
    impl OrderingTransport for IncompletePageTransport {
        async fn send(
            &self,
            _room: &str,
            _event: &str,
            _body: &str,
            _member: &str,
            _user: u64,
        ) -> anyhow::Result<RoomMessage> {
            anyhow::bail!("unexpected send")
        }
        async fn fetch(&self, _room: &str, _after: Option<u64>) -> anyhow::Result<ReplicaPage> {
            Ok(ReplicaPage {
                name: "Shared".into(),
                roster: vec![RoomParticipant {
                    id: "bob".into(),
                    kind: RoomParticipantKind::Human,
                    display_name: "Bob".into(),
                }],
                messages: vec![],
                has_more: true,
            })
        }
    }

    #[tokio::test]
    async fn incomplete_import_remains_held_until_complete_sync_and_after_restart() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("replica.db");
        let room = RoomKey::new("shared");
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let now = chrono::Utc::now();
        let mut owner = ocean_store::SqliteRoomStore::open_in_memory().unwrap();
        owner.create(room.clone(), "Shared", None, now).unwrap();
        owner.add_participant(&room, bob.clone(), now).unwrap();
        owner
            .configure_room_replication(&room, "node-a", true)
            .unwrap();
        let mut replica = ocean_store::SqliteRoomStore::open(&path).unwrap();
        replica
            .provision_room_replica(&room, "Shared", "node-a", &[bob], now)
            .unwrap();
        let replica = Arc::new(Mutex::new(replica));
        let fence = crate::room_permit::AuthorityFence::for_test();
        assert!(synchronize_guarded(
            &replica,
            &fence,
            &room,
            "node-b",
            "bob",
            2,
            "node-a",
            &IncompletePageTransport,
            None,
        )
        .await
        .is_err());
        assert!(replica.lock().unwrap().replica_import_held(&room).unwrap());
        let transport = RejectionTransport(Arc::new(Mutex::new(owner)));
        synchronize_guarded(
            &replica, &fence, &room, "node-b", "bob", 2, "node-a", &transport, None,
        )
        .await
        .unwrap();
        assert!(!replica.lock().unwrap().replica_import_held(&room).unwrap());
        let mut remembered = None;
        let mut first = fence.acquire([9; 32], || true).await.unwrap().unwrap();
        let listener = tokio::spawn(async move {
            first.cancelled().await;
        });
        assert!(fetch_or_hold(
            &OfflineTransport,
            &replica,
            &fence,
            &room,
            None,
            true,
            &mut remembered
        )
        .await
        .is_err());
        listener.await.unwrap();
        assert!(replica.lock().unwrap().replica_import_held(&room).unwrap());
        let mut unrelated = fence.acquire([10; 32], || true).await.unwrap().unwrap();
        assert!(fetch_or_hold(
            &OfflineTransport,
            &replica,
            &fence,
            &room,
            None,
            true,
            &mut remembered
        )
        .await
        .is_err());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), unrelated.cancelled())
                .await
                .is_err()
        );
        drop(unrelated);
        drop(replica);
        assert!(ocean_store::SqliteRoomStore::open(&path)
            .unwrap()
            .replica_import_held(&room)
            .unwrap());
    }
    #[async_trait::async_trait]
    impl OrderingTransport for RejectionTransport {
        async fn send_work(
            &self,
            room: &str,
            item: &ocean_store::ReplicationWorkPending,
        ) -> anyhow::Result<WorkDelivery> {
            assert_eq!(
                self.0
                    .lock()
                    .unwrap()
                    .reject_ordering_work(&RoomKey::new(room), item)?,
                ocean_store::OrderingRejection::Rejected
            );
            Ok(WorkDelivery::Rejected(ocean_store::ReplicationRejection {
                item: item.clone(),
                reason: "policy_denied".into(),
            }))
        }
        async fn send(
            &self,
            room: &str,
            event: &str,
            body: &str,
            member: &str,
            user: u64,
        ) -> anyhow::Result<RoomMessage> {
            Ok(self.0.lock().unwrap().submit_replicated_human_message(
                &RoomKey::new(room),
                "node-b",
                member,
                user,
                event,
                body,
                chrono::Utc::now(),
            )?)
        }
        async fn fetch(&self, room: &str, after: Option<u64>) -> anyhow::Result<ReplicaPage> {
            let (name, roster, page) = self.0.lock().unwrap().authorized_replication_snapshot(
                &RoomKey::new(room),
                "bob",
                after,
            )?;
            Ok(ReplicaPage {
                name,
                roster,
                messages: page.messages,
                has_more: page.has_more,
            })
        }
    }

    #[tokio::test]
    async fn durable_rejection_unblocks_the_next_ordered_submission() {
        let room = RoomKey::new("shared");
        let now = chrono::Utc::now();
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let mut owner = ocean_store::SqliteRoomStore::open_in_memory().unwrap();
        owner.create(room.clone(), "Shared", None, now).unwrap();
        owner.add_participant(&room, bob.clone(), now).unwrap();
        owner
            .configure_room_replication(&room, "node-a", true)
            .unwrap();
        let mut replica = ocean_store::SqliteRoomStore::open_in_memory().unwrap();
        replica
            .provision_room_replica(&room, "Shared", "node-a", &[bob], now)
            .unwrap();
        let work = ocean_store::ReplicationWorkPending {
            event_id: "denied".into(),
            source_node: "node-b".into(),
            author_id: "bob".into(),
            user_id: 2,
            body: "work".into(),
            job_id: "job".into(),
            repo: "org/repo".into(),
            harness: "ocean".into(),
        };
        replica.enqueue_replica_work(&room, &work).unwrap();
        replica
            .enqueue_replica_message(&room, "node-b", "bob", 2, "next", "after rejection")
            .unwrap();
        let owner = Arc::new(Mutex::new(owner));
        let replica = Arc::new(Mutex::new(replica));
        synchronize_once(
            &replica,
            &room,
            "node-b",
            "bob",
            2,
            "node-a",
            &RejectionTransport(owner.clone()),
        )
        .await
        .unwrap();
        assert!(replica
            .lock()
            .unwrap()
            .pending_replica_ordered(&room, "node-b", "bob", 2)
            .unwrap()
            .is_empty());
        assert_eq!(
            owner.lock().unwrap().transcript(&room, None).unwrap(),
            replica.lock().unwrap().transcript(&room, None).unwrap()
        );
        replica
            .lock()
            .unwrap()
            .enqueue_replica_work(&room, &work)
            .unwrap();
        assert!(replica
            .lock()
            .unwrap()
            .pending_replica_work(&room)
            .unwrap()
            .is_empty());
    }
    #[tokio::test]
    async fn replica_work_retries_after_lost_response_but_revocation_blocks_delivery_after_restart()
    {
        let temp = tempfile::tempdir().unwrap();
        let room = RoomKey::new("shared");
        let now = chrono::Utc::now();
        let bob = RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        };
        let mut owner = ocean_store::SqliteRoomStore::open_in_memory().unwrap();
        owner.create(room.clone(), "Shared", None, now).unwrap();
        owner.add_participant(&room, bob.clone(), now).unwrap();
        owner
            .configure_room_replication(&room, "node-a", true)
            .unwrap();
        let path = temp.path().join("replica.db");
        let mut replica = ocean_store::SqliteRoomStore::open(&path).unwrap();
        replica
            .provision_room_replica(&room, "Shared", "node-a", &[bob.clone()], now)
            .unwrap();
        let work = ocean_store::ReplicationWorkPending {
            event_id: "event-1".into(),
            source_node: "node-b".into(),
            author_id: "bob".into(),
            user_id: 2,
            body: "fix it".into(),
            job_id: "job-1".into(),
            repo: "owner/repo".into(),
            harness: "ocean".into(),
        };
        replica.enqueue_replica_work(&room, &work).unwrap();
        let owner = Arc::new(Mutex::new(owner));
        let transport = FakeTransport {
            owner: owner.clone(),
            lose_first_response: AtomicBool::new(true),
            corrupt_work_receipt: AtomicBool::new(false),
            member: "bob".into(),
        };
        let replica = Arc::new(Mutex::new(replica));
        assert!(
            synchronize_once(&replica, &room, "node-b", "alice", 2, "node-a", &transport)
                .await
                .is_err()
        );
        assert!(owner
            .lock()
            .unwrap()
            .factory_job("job-1")
            .unwrap()
            .is_none());
        assert!(
            synchronize_once(&replica, &room, "node-b", "bob", 2, "node-a", &transport)
                .await
                .is_err()
        );
        assert_eq!(
            replica.lock().unwrap().pending_replica_work(&room).unwrap(),
            vec![work.clone()]
        );
        // A revoked member cannot finish even an earlier request on restart.
        owner
            .lock()
            .unwrap()
            .remove_participant(&room, "bob", now)
            .unwrap();
        drop(replica);
        let replica = Arc::new(Mutex::new(
            ocean_store::SqliteRoomStore::open(&path).unwrap(),
        ));
        assert!(
            synchronize_once(&replica, &room, "node-b", "bob", 2, "node-a", &transport)
                .await
                .is_err()
        );
        assert_eq!(
            replica.lock().unwrap().pending_replica_work(&room).unwrap(),
            vec![work.clone()]
        );
        owner
            .lock()
            .unwrap()
            .add_participant(&room, bob, now)
            .unwrap();
        transport.corrupt_work_receipt.store(true, Ordering::SeqCst);
        assert!(
            synchronize_once(&replica, &room, "node-b", "bob", 2, "node-a", &transport)
                .await
                .is_err()
        );
        assert_eq!(
            replica
                .lock()
                .unwrap()
                .pending_replica_work(&room)
                .unwrap()
                .len(),
            1
        );
        transport
            .corrupt_work_receipt
            .store(false, Ordering::SeqCst);
        synchronize_once(&replica, &room, "node-b", "bob", 2, "node-a", &transport)
            .await
            .unwrap();
        assert!(replica
            .lock()
            .unwrap()
            .pending_replica_work(&room)
            .unwrap()
            .is_empty());
        {
            let mut store = replica.lock().unwrap();
            store.enqueue_replica_work(&room, &work).unwrap();
            let mut changed = work.clone();
            changed.repo = "owner/other".into();
            assert!(store.enqueue_replica_work(&room, &changed).is_err());
            assert!(store
                .enqueue_replica_message(&room, "node-b", "bob", 2, "event-1", "fix it")
                .is_err());
            assert!(store.pending_replica_work(&room).unwrap().is_empty());
        }
        assert_eq!(
            replica.lock().unwrap().transcript(&room, None).unwrap(),
            owner.lock().unwrap().transcript(&room, None).unwrap()
        );
        assert!(owner
            .lock()
            .unwrap()
            .submit_replicated_human_message(&room, "node-b", "bob", 2, "event-1", "fix it", now)
            .is_err());
        drop(replica);
        let mut reopened = ocean_store::SqliteRoomStore::open(&path).unwrap();
        reopened.enqueue_replica_work(&room, &work).unwrap();
        let mut changed = work;
        changed.harness = "cursor".into();
        assert!(reopened.enqueue_replica_work(&room, &changed).is_err());
        assert!(reopened.pending_replica_work(&room).unwrap().is_empty());
    }
    #[tokio::test]
    async fn restart_with_rebound_local_member_never_reauthors_message_or_work() {
        for work in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let room = RoomKey::new("shared");
            let now = chrono::Utc::now();
            let roster: Vec<_> = ["bob", "alice"]
                .into_iter()
                .map(|id| RoomParticipant {
                    id: id.into(),
                    kind: RoomParticipantKind::Human,
                    display_name: id.into(),
                })
                .collect();
            let mut owner = ocean_store::SqliteRoomStore::open_in_memory().unwrap();
            owner.create(room.clone(), "Shared", None, now).unwrap();
            for member in &roster {
                owner.add_participant(&room, member.clone(), now).unwrap();
            }
            owner
                .configure_room_replication(&room, "node-a", true)
                .unwrap();
            let path = temp.path().join("replica.db");
            let mut replica = ocean_store::SqliteRoomStore::open(&path).unwrap();
            replica
                .provision_room_replica(&room, "Shared", "node-a", &roster, now)
                .unwrap();
            if work {
                replica
                    .enqueue_replica_work(
                        &room,
                        &ocean_store::ReplicationWorkPending {
                            event_id: "event".into(),
                            source_node: "node-b".into(),
                            author_id: "bob".into(),
                            user_id: 2,
                            body: "do work".into(),
                            job_id: "job".into(),
                            repo: "owner/repo".into(),
                            harness: "ocean".into(),
                        },
                    )
                    .unwrap();
            } else {
                replica
                    .enqueue_replica_message(&room, "node-b", "bob", 2, "event", "do work")
                    .unwrap();
            }
            drop(replica);
            let replica = Arc::new(Mutex::new(
                ocean_store::SqliteRoomStore::open(&path).unwrap(),
            ));
            assert!(replica
                .lock()
                .unwrap()
                .pending_replica_batch(&room, "node-b", "bob", 3)
                .is_err());
            // A refreshed local roster hides Bob from the ordinary pending
            // projections. The raw queue must still fence Alice's rebind.
            replica
                .lock()
                .unwrap()
                .apply_replica_roster(&room, "node-a", &[roster[1].clone()])
                .unwrap();
            assert!(replica
                .lock()
                .unwrap()
                .pending_replica_batch(&room, "node-b", "alice", 2)
                .is_err());
            let before = owner.transcript(&room, None).unwrap();
            let owner = Arc::new(Mutex::new(owner));
            let transport = FakeTransport {
                owner: owner.clone(),
                lose_first_response: AtomicBool::new(false),
                corrupt_work_receipt: AtomicBool::new(false),
                member: "alice".into(),
            };
            assert!(
                synchronize_once(&replica, &room, "node-b", "bob", 3, "node-a", &transport)
                    .await
                    .is_err()
            );
            assert!(
                synchronize_once(&replica, &room, "node-b", "alice", 2, "node-a", &transport)
                    .await
                    .is_err()
            );
            assert_eq!(
                owner.lock().unwrap().transcript(&room, None).unwrap(),
                before
            );
            assert!(owner.lock().unwrap().factory_job("job").unwrap().is_none());
        }
    }
    #[tokio::test]
    async fn replication_reply_size_limit_covers_content_length_and_chunked() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        async fn response(raw: &'static str) -> hyper::Response<hyper::body::Incoming> {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 1024];
                let _ = socket.read(&mut request).await;
                socket.write_all(raw.as_bytes()).await.unwrap();
            });
            let socket = tokio::net::TcpStream::connect(address).await.unwrap();
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(socket))
                    .await
                    .unwrap();
            tokio::spawn(async move {
                let _ = connection.await;
            });
            sender
                .send_request(
                    hyper::Request::builder()
                        .uri("/")
                        .header("host", "localhost")
                        .body(http_body_util::Empty::<hyper::body::Bytes>::new())
                        .unwrap(),
                )
                .await
                .unwrap()
        }
        let normal =
            response("HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\n{\"x\":1}")
                .await;
        let value: Value = bounded_json(normal, 16).await.unwrap();
        assert_eq!(value["x"], 1);
        let large =
            response("HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n").await;
        assert!(bounded_json::<Value>(large, 16)
            .await
            .unwrap_err()
            .to_string()
            .contains("size limit"));
        let chunked = response("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n8\r\n12345678\r\n9\r\n123456789\r\n0\r\n\r\n").await;
        assert!(bounded_json::<Value>(chunked, 16)
            .await
            .unwrap_err()
            .to_string()
            .contains("size limit"));
    }
    #[tokio::test]
    async fn response_loss_retries_without_duplicate_and_replica_imports_ordered_log() {
        let now = chrono::Utc::now();
        let room = RoomKey::new("shared");
        let roster = vec![RoomParticipant {
            id: "bob".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Bob".into(),
        }];
        let mut owner = ocean_store::SqliteRoomStore::open_in_memory().unwrap();
        owner.create(room.clone(), "Shared", None, now).unwrap();
        owner
            .add_participant(&room, roster[0].clone(), now)
            .unwrap();
        owner
            .configure_room_replication(&room, "node-a", true)
            .unwrap();
        let mut replica = ocean_store::SqliteRoomStore::open_in_memory().unwrap();
        replica
            .provision_room_replica(&room, "Shared", "node-a", &roster, now)
            .unwrap();
        replica
            .enqueue_replica_message(&room, "node-b", "bob", 2, "e1", "work")
            .unwrap();
        let replica = Arc::new(Mutex::new(replica));
        let owner = Arc::new(Mutex::new(owner));
        let transport = FakeTransport {
            owner: owner.clone(),
            lose_first_response: AtomicBool::new(true),
            corrupt_work_receipt: AtomicBool::new(false),
            member: "bob".into(),
        };
        assert!(
            synchronize_once(&replica, &room, "node-b", "alice", 2, "node-a", &transport)
                .await
                .is_err()
        );
        assert_eq!(
            owner.lock().unwrap().transcript(&room, None).unwrap().len(),
            1
        );
        assert!(
            synchronize_once(&replica, &room, "node-b", "bob", 2, "node-a", &transport)
                .await
                .is_err()
        );
        assert_eq!(
            replica
                .lock()
                .unwrap()
                .pending_replica_messages(&room)
                .unwrap()
                .len(),
            1
        );
        synchronize_once(&replica, &room, "node-b", "bob", 2, "node-a", &transport)
            .await
            .unwrap();
        assert!(replica
            .lock()
            .unwrap()
            .pending_replica_messages(&room)
            .unwrap()
            .is_empty());
        {
            let mut store = replica.lock().unwrap();
            store
                .enqueue_replica_message(&room, "node-b", "bob", 2, "e1", "work")
                .unwrap();
            assert!(store
                .enqueue_replica_message(&room, "node-b", "bob", 2, "e1", "changed")
                .is_err());
            assert!(store.pending_replica_messages(&room).unwrap().is_empty());
        }
        assert_eq!(
            replica.lock().unwrap().transcript(&room, None).unwrap(),
            owner.lock().unwrap().transcript(&room, None).unwrap()
        );
        assert_eq!(
            owner.lock().unwrap().transcript(&room, None).unwrap().len(),
            2
        );
        let alice = RoomParticipant {
            id: "alice".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Alice".into(),
        };
        owner
            .lock()
            .unwrap()
            .add_participant(&room, alice, now)
            .unwrap();
        synchronize_once(&replica, &room, "node-b", "bob", 2, "node-a", &transport)
            .await
            .unwrap();
        assert_eq!(
            replica
                .lock()
                .unwrap()
                .room_participants(&room)
                .unwrap()
                .len(),
            2
        );
        owner
            .lock()
            .unwrap()
            .remove_participant(&room, "alice", now)
            .unwrap();
        synchronize_once(&replica, &room, "node-b", "bob", 2, "node-a", &transport)
            .await
            .unwrap();
        assert_eq!(
            replica.lock().unwrap().room_participants(&room).unwrap(),
            roster
        );
        owner
            .lock()
            .unwrap()
            .remove_participant(&room, "bob", now)
            .unwrap();
        assert!(
            synchronize_once(&replica, &room, "node-b", "bob", 2, "node-a", &transport)
                .await
                .is_err()
        );
    }
}
