//! Bounded, connection-bound authority for replica reads.
//!
//! The ordering node retains an authority guard for the full server window even
//! if the connection or request is cancelled. The replica expires its grant
//! using a suspend-aware local clock measured from *before* it starts connecting.
//! This module does not enable client routes: callers must also hold their
//! local response fence and check `ReplicaLease::valid` for every emitted chunk.
//!
//! The 3:1 duration margin requires a documented upper bound on relative
//! clock-rate error; until that platform assumption is independently proven,
//! this protocol must not be used to open replica access.
#![allow(dead_code)]

use std::{
    convert::Infallible,
    sync::{Arc, OnceLock},
    time::Duration,
};

use axum::{
    body::Body,
    extract::{ConnectInfo, Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Extension,
};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use ocean_core::RoomKey;
use ocean_store::AuthorityEnrollment;
use tokio::sync::{mpsc, watch, Semaphore};
use tokio_stream::{wrappers::ReceiverStream, Stream, StreamExt};

use crate::{
    persistent_rooms::RoomStoreHandle, room_permit::ORDERING_LEASE_WINDOW,
    room_replication::TailnetHttpTransport, room_tls::RoomConnectionInfo, AppState,
};

const CLIENT_LEASE_WINDOW: Duration = Duration::from_secs(1);
const CHECK_INTERVAL: Duration = Duration::from_millis(25);
const GRANT: &[u8] = b"ocean-replica-authority-v1\n";
const MAX_LEASES: usize = 1024;

fn current_ordering_authority(
    state: &AppState,
    room: &RoomKey,
    enrollment: &AuthorityEnrollment,
) -> bool {
    let Ok(store) = state.rooms.lock() else {
        return false;
    };
    store
        .ordering_live_authority(room, enrollment)
        .unwrap_or(false)
}

/// This handler must only be reached via the direct mTLS room listener, whose
/// verified client leaf and closer belong to the accepted socket. It does not
/// accept a caller-provided principal or node identity.
pub(crate) async fn issue(
    State(state): State<AppState>,
    Path(raw_room): Path<String>,
    enrollment: Option<Extension<AuthorityEnrollment>>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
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
        || raw_room.is_empty()
        || raw_room.trim() != raw_room
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    static CAPACITY: OnceLock<Arc<Semaphore>> = OnceLock::new();
    let Ok(capacity) = CAPACITY
        .get_or_init(|| Arc::new(Semaphore::new(MAX_LEASES)))
        .clone()
        .try_acquire_owned()
    else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let room = RoomKey::new(raw_room);
    let permit = match state
        .room_authority_fence
        .acquire_stream(enrollment.certificate_sha256, closer, || {
            current_ordering_authority(&state, &room, &enrollment)
        })
        .await
    {
        Ok(Some(permit)) => permit,
        _ => return StatusCode::FORBIDDEN.into_response(),
    };

    // This task, rather than the HTTP response, owns the authority guard. A
    // client disconnect, backpressure, revoked socket or dropped HTTP body
    // must not end the server window early. A daemon restart is covered by
    // the fence's startup quarantine of the same duration.
    let (sender, receiver) = mpsc::channel::<Result<Bytes, Infallible>>(1);
    tokio::spawn(async move {
        let _capacity = capacity;
        let _permit = permit;
        let _ = sender.try_send(Ok(Bytes::from_static(GRANT)));
        tokio::time::sleep(ORDERING_LEASE_WINDOW).await;
        drop(sender);
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONNECTION, "close")
        .body(Body::from_stream(ReceiverStream::new(receiver)))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// A suspend-aware local monotonic clock. A platform without an appropriate
/// clock must deny access, not substitute wall time or a sleep-stopping clock.
fn continuous_now() -> anyhow::Result<Duration> {
    #[cfg(target_os = "macos")]
    let clock = libc::CLOCK_MONOTONIC;
    #[cfg(target_os = "linux")]
    let clock = libc::CLOCK_BOOTTIME;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let mut stamp = std::mem::MaybeUninit::<libc::timespec>::uninit();
        // SAFETY: `stamp` points to valid writable timespec storage; the
        // successful system call initializes it before assume_init.
        if unsafe { libc::clock_gettime(clock, stamp.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let stamp = unsafe { stamp.assume_init() };
        anyhow::ensure!(
            stamp.tv_sec >= 0 && (0..1_000_000_000).contains(&stamp.tv_nsec),
            "invalid monotonic time"
        );
        Ok(Duration::new(stamp.tv_sec as u64, stamp.tv_nsec as u32))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    anyhow::bail!("suspend-aware clock unavailable on this platform")
}

fn within_window(start: Duration, now: Duration) -> bool {
    now.checked_sub(start)
        .is_some_and(|elapsed| elapsed < CLIENT_LEASE_WINDOW)
}

/// Explicit operator-provided connection target and already loaded TLS
/// credentials. The target must be literal tailnet IP and its exact current
/// certificate enrollment must be supplied by the local authority store.
pub(crate) struct ReplicaLeaseTarget {
    pub(crate) transport: TailnetHttpTransport,
    pub(crate) local: AuthorityEnrollment,
    pub(crate) rooms: RoomStoreHandle,
}

struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);
impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// An active upstream grant for one specific room and local principal. Loss
/// of its exact control connection, expiration, local revocation, pending
/// import, or inability to read the clock or store invalidates it.
pub(crate) struct ReplicaLease {
    started: Duration,
    active: watch::Receiver<bool>,
    _monitor: AbortOnDrop<()>,
    room: RoomKey,
    ordering: AuthorityEnrollment,
    local: AuthorityEnrollment,
    rooms: RoomStoreHandle,
}

impl ReplicaLease {
    pub(crate) fn valid(&self) -> bool {
        if self.active.has_changed().is_err()
            || !*self.active.borrow()
            || !continuous_now().is_ok_and(|now| within_window(self.started, now))
        {
            return false;
        }
        let authorized = self
            .rooms
            .lock()
            .ok()
            .and_then(|store| {
                store
                    .replica_live_authority(&self.room, &self.ordering, &self.local)
                    .ok()
            })
            .unwrap_or(false);
        // The store mutex or SQLite's write reservation can block. Recheck the
        // connection and suspend-aware deadline *after* that wait as well.
        authorized
            && self.active.has_changed().is_ok()
            && *self.active.borrow()
            && continuous_now().is_ok_and(|now| within_window(self.started, now))
    }
}

/// Open a fresh direct mTLS connection to the pinned ordering node. The
/// deadline begins before any socket operation, so a delayed grant cannot
/// extend the replica window. No HTTP is sent before the server pin verifies.
pub(crate) async fn acquire(
    target: ReplicaLeaseTarget,
    room: RoomKey,
) -> anyhow::Result<ReplicaLease> {
    let started = continuous_now()?;
    anyhow::ensure!(
        !room.as_str().is_empty() && room.as_str().trim() == room.as_str(),
        "invalid room"
    );
    let result = tokio::time::timeout(CLIENT_LEASE_WINDOW, async {
        let (stream, ordering) = target.transport.connect_live_tls().await?;
        anyhow::ensure!(
            target
                .rooms
                .lock()
                .map_err(|_| anyhow::anyhow!("room store unavailable"))?
                .replica_live_authority(&room, &ordering, &target.local)?,
            "local replica authority unavailable"
        );
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream)).await?;
        let driver = AbortOnDrop(tokio::spawn(async move {
            let _ = connection.await;
        }));
        let mut url = reqwest::Url::parse(&format!("http://{}/", target.transport.address))?;
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid ordering address"))?
            .extend([
                "v1",
                "rooms",
                "persistent",
                room.as_str(),
                "replication",
                "authority",
            ]);
        let request = hyper::Request::builder()
            .method(hyper::Method::GET)
            .uri(url.path())
            .header(header::HOST, target.transport.address.to_string())
            .header(header::CONNECTION, "close")
            .body(Full::new(Bytes::new()))?;
        let response = sender.send_request(request).await?;
        anyhow::ensure!(
            response.status() == StatusCode::OK,
            "ordering authority denied"
        );
        let mut body = response.into_body();
        let mut received = Vec::with_capacity(GRANT.len());
        while received.len() < GRANT.len() {
            let frame = body
                .frame()
                .await
                .ok_or_else(|| anyhow::anyhow!("ordering grant closed"))??;
            if let Ok(bytes) = frame.into_data() {
                anyhow::ensure!(
                    received.len().saturating_add(bytes.len()) <= GRANT.len(),
                    "invalid ordering grant"
                );
                received.extend_from_slice(&bytes);
            }
        }
        anyhow::ensure!(received == GRANT, "invalid ordering grant");
        anyhow::ensure!(
            within_window(started, continuous_now()?),
            "ordering grant expired"
        );
        let (alive, active) = watch::channel(true);
        let monitor = AbortOnDrop(tokio::spawn(async move {
            let _sender = sender;
            let _driver = driver;
            // Any additional payload, framing error or EOF ends authority.
            let _ = body.frame().await;
            alive.send_replace(false);
        }));
        let lease = ReplicaLease {
            started,
            active,
            _monitor: monitor,
            room,
            ordering,
            local: target.local,
            rooms: target.rooms,
        };
        anyhow::ensure!(lease.valid(), "replica authority changed during grant");
        Ok(lease)
    })
    .await;
    result.map_err(|_| anyhow::anyhow!("ordering grant timed out"))?
}

/// Stops before yielding another item if the upstream connection is lost,
/// the suspend-aware deadline expires, or local authority changes. The caller
/// must additionally hold a local authority permit through response delivery.
pub(crate) fn guard_stream<T, S>(source: S, mut lease: ReplicaLease) -> impl Stream<Item = T> + Send
where
    T: Send + 'static,
    S: Stream<Item = T> + Send + 'static,
{
    async_stream::stream! {
        tokio::pin!(source);
        loop {
            if !lease.valid() { break; }
            tokio::select! {
                biased;
                _ = lease.active.changed() => break,
                _ = tokio::time::sleep(CHECK_INTERVAL) => {},
                item = source.next() => match item {
                    Some(item) if lease.valid() => yield item,
                    _ => break,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::{routing::get, Router};
    use ocean_core::{RoomParticipant, RoomParticipantKind};
    use ocean_store::{RoomStore, SqliteRoomStore};
    use std::sync::Mutex;

    struct Fixture {
        _tls: tempfile::TempDir,
        _state_dir: tempfile::TempDir,
        state: AppState,
        room: RoomKey,
        target: ReplicaLeaseTarget,
        server: tokio::task::JoinHandle<()>,
        enrolled: AuthorityEnrollment,
    }

    async fn fixture(delay: bool) -> Fixture {
        let (tls_dir, alice_tls, bob_tls, alice_pin, bob_pin) = crate::room_tls::tests::fixture();
        let state_dir = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&state_dir);
        let room = RoomKey::new("shared");
        let person = RoomParticipant {
            id: "alice".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Alice".into(),
        };
        let enrolled = {
            let mut store = state.rooms.lock().unwrap();
            store
                .create(room.clone(), "Shared", None, chrono::Utc::now())
                .unwrap();
            store
                .add_participant(&room, person.clone(), chrono::Utc::now())
                .unwrap();
            store
                .configure_room_replication(&room, "nodekey:bob", true)
                .unwrap();
            store
                .authority_enroll(*alice_pin.as_bytes(), "nodekey:alice", 1, "alice")
                .unwrap()
        };
        let mut replica = SqliteRoomStore::open_in_memory().unwrap();
        let ordering = replica
            .authority_enroll(*bob_pin.as_bytes(), "nodekey:bob", 2, "bob")
            .unwrap();
        let local = replica
            .authority_enroll(*alice_pin.as_bytes(), "nodekey:alice", 1, "alice")
            .unwrap();
        replica
            .provision_room_replica_bound(
                &room,
                "Shared",
                "nodekey:bob",
                &[person],
                chrono::Utc::now(),
                &ordering,
            )
            .unwrap();
        let generation = replica
            .begin_replica_import_bound(&room, &ordering)
            .unwrap();
        assert!(replica
            .finish_replica_import_bound(&room, generation, &ordering)
            .unwrap());
        let rooms = Arc::new(Mutex::new(replica));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let listener = crate::room_tls::RoomTlsListener::new(listener, bob_tls);
        let app = if delay {
            Router::new().route(
                "/v1/rooms/persistent/{key}/replication/authority",
                get(|| async {
                    tokio::time::sleep(Duration::from_millis(1200)).await;
                    StatusCode::OK
                }),
            )
        } else {
            Router::new()
                .route(
                    "/v1/rooms/persistent/{key}/replication/authority",
                    get(issue),
                )
                .with_state(state.clone())
                .layer(Extension(enrolled.clone()))
        };
        let server = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<RoomConnectionInfo>(),
            )
            .await;
        });
        let target = ReplicaLeaseTarget {
            transport: TailnetHttpTransport {
                address,
                ordering_node: "nodekey:bob".into(),
                provider: Arc::new(crate::tailnet::TailscaleLocalApi::new("/unused".into())),
                tls: Some(crate::room_replication::ReplicaTls {
                    tls: alice_tls,
                    server_name: "ocean-room.test".into(),
                    rooms: rooms.clone(),
                }),
            },
            local,
            rooms,
        };
        Fixture {
            _tls: tls_dir,
            _state_dir: state_dir,
            state,
            room,
            target,
            server,
            enrolled,
        }
    }

    #[tokio::test]
    async fn live_tls_grant_closes_on_revoke_without_early_acknowledgement() {
        let f = fixture(false).await;
        let lease = acquire(f.target, f.room.clone()).await.unwrap();
        assert!(lease.valid());
        let pin = f.enrolled.certificate_sha256;
        assert!(f
            .state
            .rooms
            .lock()
            .unwrap()
            .authority_begin_revoke(&pin)
            .unwrap());
        let state = f.state.clone();
        // Tests use a shorter drain timeout than the ordering lease. A timeout
        // must not acknowledge revocation, even though the socket is closed.
        let result = state
            .room_authority_fence
            .revoke(pin, || {
                state
                    .rooms
                    .lock()
                    .unwrap()
                    .authority_revoke(&pin)
                    .map_err(anyhow::Error::from)
            })
            .await;
        assert!(result.is_err());
        tokio::time::timeout(Duration::from_secs(2), async {
            while lease.valid() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        // After the full server window drains, a retry can finalize the revoke.
        tokio::time::sleep(ORDERING_LEASE_WINDOW).await;
        assert!(state
            .room_authority_fence
            .revoke(pin, || {
                state
                    .rooms
                    .lock()
                    .unwrap()
                    .authority_revoke(&pin)
                    .map_err(anyhow::Error::from)
            })
            .await
            .unwrap());
        f.server.abort();
    }

    #[tokio::test]
    async fn a_delayed_grant_never_extends_the_original_client_deadline() {
        let f = fixture(true).await;
        assert!(acquire(f.target, f.room).await.is_err());
        f.server.abort();
    }

    #[tokio::test]
    async fn live_grant_expires_even_if_the_connection_remains_open() {
        let f = fixture(false).await;
        let lease = acquire(f.target, f.room).await.unwrap();
        assert!(lease.valid());
        tokio::time::sleep(CLIENT_LEASE_WINDOW + Duration::from_millis(50)).await;
        assert!(!lease.valid());
        f.server.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn store_wait_cannot_extend_a_valid_grant() {
        let f = fixture(false).await;
        let rooms = f.target.rooms.clone();
        let lease = acquire(f.target, f.room).await.unwrap();
        let store_guard = rooms.lock().unwrap();
        let (started, received) = std::sync::mpsc::channel();
        let check = std::thread::spawn(move || {
            started.send(()).unwrap();
            lease.valid()
        });
        received.recv().unwrap();
        // The ordering socket remains open for 3s, but the client deadline
        // expires while its authority check waits on the local store.
        tokio::time::sleep(CLIENT_LEASE_WINDOW + Duration::from_millis(100)).await;
        drop(store_guard);
        assert!(!check.join().unwrap());
        f.server.abort();
    }

    #[test]
    fn replica_deadline_starts_before_network_and_rejects_backwards_time() {
        let start = Duration::from_secs(100);
        assert!(within_window(start, start));
        assert!(within_window(start, start + Duration::from_millis(999)));
        assert!(!within_window(start, start + Duration::from_secs(1)));
        assert!(!within_window(start, start - Duration::from_nanos(1)));
        assert!(continuous_now().is_ok());
    }
}
