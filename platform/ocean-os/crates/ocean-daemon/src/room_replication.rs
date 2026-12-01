//! Authenticated ordering-node transcript reads and replay-safe submissions.
use crate::{
    persistent_rooms::{publish_room_wake, with_rooms},
    tailnet::PeerIdentity,
    AppState,
};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Extension, Json,
};
use ocean_core::RoomKey;
use ocean_store::RoomStore;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Submission {
    event_id: String,
    body: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Page {
    after_seq: Option<u64>,
}

pub(crate) async fn submit(
    State(state): State<AppState>,
    Extension(peer): Extension<PeerIdentity>,
    Path(key): Path<String>,
    Json(req): Json<Submission>,
) -> (StatusCode, Json<Value>) {
    let room = RoomKey::new(key);
    let result = with_rooms(&state, |store| {
        store.submit_replicated_human_message(
            &room,
            &peer.node_key,
            &peer.member_id,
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
        if !store
            .room_participants(&room)?
            .iter()
            .any(|p| p.id == peer.member_id && p.kind == ocean_core::RoomParticipantKind::Human)
        {
            return Err(ocean_store::RoomStoreError::Encode(
                "not a room member".into(),
            ));
        }
        if !store
            .room_replication_config(&room)?
            .is_some_and(|(_, ordering)| ordering)
        {
            return Err(ocean_store::RoomStoreError::Encode(
                "not room ordering node".into(),
            ));
        }
        store.transcript_page(&room, page.after_seq, Some(128))
    });
    match result {
        Ok(p) => (
            StatusCode::OK,
            Json(
                json!({"ok":true,"messages":p.messages,"next_seq":p.next_seq,"has_more":p.has_more}),
            ),
        ),
        Err(_) => (
            StatusCode::CONFLICT,
            Json(json!({"ok":false,"error":"replication_unavailable"})),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_core::{RoomParticipant, RoomParticipantKind};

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
        };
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
    ) -> anyhow::Result<ocean_core::RoomMessage>;
    async fn fetch(
        &self,
        room: &str,
        after: Option<u64>,
    ) -> anyhow::Result<Vec<ocean_core::RoomMessage>>;
}

/// One bounded retry step. Lost responses are safe: ordering-node submission
/// uses the same durable event ID; outbox removal waits for local log import.
pub(crate) async fn synchronize_once(
    rooms: &crate::persistent_rooms::RoomStoreHandle,
    room: &RoomKey,
    local_node: &str,
    ordering_node: &str,
    transport: &dyn OrderingTransport,
) -> anyhow::Result<()> {
    let pending = crate::persistent_rooms::with_rooms_handle(rooms, |store| {
        store.pending_replica_messages(room)
    })?;
    for item in pending {
        if item.source_node != local_node {
            anyhow::bail!("outbox node identity changed");
        }
        let accepted = transport
            .send(room.as_str(), &item.event_id, &item.body)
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
            let messages = transport.fetch(room.as_str(), after).await?;
            if messages.is_empty() {
                break;
            }
            for message in messages {
                crate::persistent_rooms::with_rooms_handle(rooms, |store| {
                    store.ingest_replicated_room_message(room, ordering_node, &message)
                })?;
            }
        }
        let confirmed = crate::persistent_rooms::with_rooms_handle(rooms, |store| {
            store.confirm_replica_message(room, &item, accepted.seq)
        })?;
        if !confirmed {
            anyhow::bail!("replica outbox entry changed");
        }
    }
    // Pull remote work even when this node did not submit anything.
    for _ in 0..32 {
        let after = crate::persistent_rooms::with_rooms_handle(rooms, |store| {
            store.room_latest_durable_seq(room)
        })?;
        let messages = transport.fetch(room.as_str(), after).await?;
        if messages.is_empty() {
            break;
        }
        for message in messages {
            crate::persistent_rooms::with_rooms_handle(rooms, |store| {
                store.ingest_replicated_room_message(room, ordering_node, &message)
            })?;
        }
    }
    Ok(())
}

/// HTTP over a Tailscale address, revalidated with local WhoIs before each
/// request. No proxy, redirects, hostnames, or caller-provided shell commands.
pub(crate) struct TailnetHttpTransport {
    pub address: std::net::SocketAddr,
    pub ordering_node: String,
    pub provider: std::sync::Arc<dyn crate::tailnet::PeerProvider>,
}
impl TailnetHttpTransport {
    async fn endpoint(&self, room: &str, action: &str) -> anyhow::Result<reqwest::Url> {
        let tailnet_address = match self.address.ip() {
            std::net::IpAddr::V4(ip) => {
                let o = ip.octets();
                o[0] == 100 && (64..=127).contains(&o[1])
            }
            std::net::IpAddr::V6(ip) => {
                let s = ip.segments();
                s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
            }
        };
        if !tailnet_address || self.address.port() == 0 {
            anyhow::bail!("invalid tailnet address");
        }
        let observed = self.provider.identify(self.address).await?;
        if observed.node_key != self.ordering_node {
            anyhow::bail!("ordering node identity mismatch");
        }
        let mut url = reqwest::Url::parse(&format!("http://{}/", self.address))?;
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid ordering address"))?
            .extend(["v1", "rooms", "persistent", room, "replication", action]);
        Ok(url)
    }
    fn client() -> anyhow::Result<reqwest::Client> {
        Ok(reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(10))
            .build()?)
    }
}
#[async_trait::async_trait]
impl OrderingTransport for TailnetHttpTransport {
    async fn send(
        &self,
        room: &str,
        event_id: &str,
        body: &str,
    ) -> anyhow::Result<ocean_core::RoomMessage> {
        #[derive(Deserialize)]
        struct Reply {
            ok: bool,
            message: ocean_core::RoomMessage,
        }
        let url = self.endpoint(room, "submit").await?;
        let response: Reply = Self::client()?
            .post(url)
            .json(&json!({"event_id":event_id,"body":body}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if !response.ok {
            anyhow::bail!("ordering node rejected submission");
        }
        Ok(response.message)
    }
    async fn fetch(
        &self,
        room: &str,
        after: Option<u64>,
    ) -> anyhow::Result<Vec<ocean_core::RoomMessage>> {
        #[derive(Deserialize)]
        struct Reply {
            ok: bool,
            messages: Vec<ocean_core::RoomMessage>,
        }
        let url = self.endpoint(room, "transcript").await?;
        let mut request = Self::client()?.get(url);
        if let Some(seq) = after {
            request = request.query(&[("after_seq", seq)]);
        }
        let response: Reply = request.send().await?.error_for_status()?.json().await?;
        if !response.ok || response.messages.len() > 128 {
            anyhow::bail!("invalid ordering transcript page");
        }
        Ok(response.messages)
    }
}

#[cfg(test)]
mod sync_tests {
    use super::*;
    use ocean_core::{RoomMessage, RoomParticipant, RoomParticipantKind};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };

    struct FakeTransport {
        owner: Arc<Mutex<ocean_store::SqliteRoomStore>>,
        lose_first_response: AtomicBool,
    }
    #[async_trait::async_trait]
    impl OrderingTransport for FakeTransport {
        async fn send(
            &self,
            room: &str,
            event_id: &str,
            body: &str,
        ) -> anyhow::Result<RoomMessage> {
            let msg = self.owner.lock().unwrap().submit_replicated_human_message(
                &RoomKey::new(room),
                "node-b",
                "bob",
                event_id,
                body,
                chrono::Utc::now(),
            )?;
            if self.lose_first_response.swap(false, Ordering::SeqCst) {
                anyhow::bail!("lost response after commit");
            }
            Ok(msg)
        }
        async fn fetch(&self, room: &str, after: Option<u64>) -> anyhow::Result<Vec<RoomMessage>> {
            Ok(self
                .owner
                .lock()
                .unwrap()
                .transcript_page(&RoomKey::new(room), after, Some(128))?
                .messages)
        }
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
            .enqueue_replica_message(&room, "node-b", "bob", "e1", "work")
            .unwrap();
        let replica = Arc::new(Mutex::new(replica));
        let owner = Arc::new(Mutex::new(owner));
        let transport = FakeTransport {
            owner: owner.clone(),
            lose_first_response: AtomicBool::new(true),
        };
        assert!(
            synchronize_once(&replica, &room, "node-b", "node-a", &transport)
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
        synchronize_once(&replica, &room, "node-b", "node-a", &transport)
            .await
            .unwrap();
        assert!(replica
            .lock()
            .unwrap()
            .pending_replica_messages(&room)
            .unwrap()
            .is_empty());
        assert_eq!(
            replica.lock().unwrap().transcript(&room, None).unwrap(),
            owner.lock().unwrap().transcript(&room, None).unwrap()
        );
        assert_eq!(
            owner.lock().unwrap().transcript(&room, None).unwrap().len(),
            2
        );
    }
}
