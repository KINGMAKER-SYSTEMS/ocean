//! Certificate-bound ordering-node message stream. The legacy stream includes
//! local-only cursor and agent projections and is not a remote room protocol.
use axum::{
    extract::{ConnectInfo, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    Extension,
};
use ocean_core::RoomKey;
use ocean_store::AuthorityEnrollment;
use std::convert::Infallible;

use crate::{
    persistent_rooms::{
        room_events, room_events_error, room_resume_seq, with_rooms, RoomEventsQuery,
    },
    room_tls::RoomConnectionInfo,
    AppState, SSE_KEEPALIVE_INTERVAL,
};

fn current_authority(state: &AppState, room: &RoomKey, enrollment: &AuthorityEnrollment) -> bool {
    let Ok(store) = state.rooms.lock() else {
        return false;
    };
    store
        .ordering_live_authority(room, enrollment)
        .unwrap_or(false)
}

pub(crate) async fn events(
    State(state): State<AppState>,
    Path(raw_key): Path<String>,
    Query(query): Query<RoomEventsQuery>,
    headers: HeaderMap,
    enrollment: Option<Extension<AuthorityEnrollment>>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
) -> Response {
    // Preserve the existing direct/legacy handler where no TLS identity was
    // supplied. The room middleware still denies event routes in production.
    let (enrollment, connection) = match (enrollment, connection) {
        (None, None) => {
            return room_events(State(state), Path(raw_key), Query(query), headers)
                .await
                .into_response()
        }
        (Some(Extension(enrollment)), Some(Extension(ConnectInfo(connection)))) => {
            (enrollment, connection)
        }
        _ => {
            return room_events_error(
                StatusCode::UNAUTHORIZED,
                "room_access_denied",
                "room access denied",
            )
            .into_response()
        }
    };
    let Some(certificate) = connection.certificate.as_ref() else {
        return room_events_error(
            StatusCode::UNAUTHORIZED,
            "room_access_denied",
            "room access denied",
        )
        .into_response();
    };
    let Some(closer) = connection.closer else {
        return room_events_error(
            StatusCode::UNAUTHORIZED,
            "room_access_denied",
            "room access denied",
        )
        .into_response();
    };
    if certificate.as_bytes() != &enrollment.certificate_sha256 || raw_key.trim().is_empty() {
        return room_events_error(
            StatusCode::UNAUTHORIZED,
            "room_access_denied",
            "room access denied",
        )
        .into_response();
    }
    let resume = match room_resume_seq(&headers, &query) {
        Ok(resume) => resume,
        Err(error) => return error.into_response(),
    };
    let room = RoomKey::new(raw_key.trim());
    let permit = match state
        .room_authority_fence
        .acquire_connection(enrollment.certificate_sha256, closer, || {
            current_authority(&state, &room, &enrollment)
        })
        .await
    {
        Ok(Some(permit)) => permit,
        _ => {
            return room_events_error(
                StatusCode::FORBIDDEN,
                "room_access_denied",
                "room access denied",
            )
            .into_response()
        }
    };
    // Subscribe before replay so the durable transcript closes wake/replay gaps.
    let mut hints = state.room_wakes.subscribe();
    let source_state = state.clone();
    let source_room = room.clone();
    let source_enrollment = enrollment.clone();
    let source = async_stream::stream! {
        let mut cursor = resume;
        'tail: loop {
            let Ok(page) = with_rooms(&source_state, |store| store.ordering_room_page_bound(&source_room, &source_enrollment, cursor)) else { break };
            for message in page.messages {
                let Ok(message) = crate::room_replication::projected_replication_message(message) else { break 'tail };
                cursor = Some(message.seq);
                let seq = message.seq.to_string();
                let Ok(data) = serde_json::to_string(&message) else { break 'tail };
                yield Ok::<_, Infallible>(Event::default().id(seq).event("room_message").data(data));
            }
            if page.has_more { continue; }
            loop {
                match hints.recv().await {
                    Ok(hint) if hint.room != source_room => continue,
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => break,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break 'tail,
                }
            }
        }
    };
    let source = crate::sse_until_shutdown(source, state.shutdown.clone());
    let stream = crate::room_permit::guarded_stream(source, permit, move || {
        current_authority(&state, &room, &enrollment)
    });
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(SSE_KEEPALIVE_INTERVAL))
        .into_response()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use axum::{routing::get, Router};
    use ocean_core::{RoomMessageKind, RoomParticipant, RoomParticipantKind};
    use ocean_store::RoomStore;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    #[tokio::test]
    async fn actual_ordering_sse_closes_on_revoke_and_denies_reconnect() {
        let (_tls_dir, alice, bob, alice_pin, bob_pin) = crate::room_tls::tests::fixture();
        let tmp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&tmp);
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
                .configure_room_replication(&room, "nodekey:bob", true)
                .unwrap();
            store
                .append_message_threaded(
                    &room,
                    "system",
                    RoomParticipantKind::System,
                    RoomMessageKind::System,
                    r#"{"type":"room.agent.authority","operator_principal":"PRIVATE_AUDIT"}"#,
                    chrono::Utc::now(),
                    None,
                    Some("PRIVATE_SESSION"),
                )
                .unwrap();
            store
                .authority_enroll(*alice_pin.as_bytes(), "nodekey:alice", 1, "alice")
                .unwrap()
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let listener = crate::room_tls::RoomTlsListener::new(listener, bob);
        let app = Router::new()
            .route("/v1/rooms/persistent/{key}/events", get(events))
            .with_state(state.clone())
            .layer(Extension(enrollment));
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<RoomConnectionInfo>(),
            )
            .await
            .unwrap();
        });
        let connect = || async {
            let mut client = alice
                .connect(
                    TcpStream::connect(address).await.unwrap(),
                    "ocean-room.test".into(),
                    &bob_pin,
                )
                .await
                .unwrap();
            client
                .write_all(
                    b"GET /v1/rooms/persistent/shared/events HTTP/1.1\r\nHost: localhost\r\n\r\n",
                )
                .await
                .unwrap();
            client
        };
        let mut client = connect().await;
        let mut buf = [0u8; 2048];
        let mut output = Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !String::from_utf8_lossy(&output).contains("[room agent authority audit]") {
                let read = client.read(&mut buf).await.unwrap();
                assert!(read > 0);
                output.extend_from_slice(&buf[..read]);
            }
        })
        .await
        .unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.starts_with("HTTP/1.1 200"));
        assert!(!output.contains("PRIVATE_AUDIT") && !output.contains("PRIVATE_SESSION"));
        state
            .rooms
            .lock()
            .unwrap()
            .authority_begin_revoke(alice_pin.as_bytes())
            .unwrap();
        let removed = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            state
                .room_authority_fence
                .revoke(*alice_pin.as_bytes(), || {
                    state
                        .rooms
                        .lock()
                        .unwrap()
                        .authority_revoke(alice_pin.as_bytes())
                        .map_err(anyhow::Error::from)
                }),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(removed);
        let mut retry = connect().await;
        let read = tokio::time::timeout(std::time::Duration::from_secs(2), retry.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert!(std::str::from_utf8(&buf[..read])
            .unwrap()
            .starts_with("HTTP/1.1 403"));
        drop((client, retry));
        server.abort();
    }

    #[tokio::test]
    async fn oversized_legacy_row_ends_sse_without_exposing_it() {
        let (_dir, alice, bob, alice_pin, bob_pin) = crate::room_tls::tests::fixture();
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let room = RoomKey::new("oversized");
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
                .configure_room_replication(&room, "nodekey:bob", true)
                .unwrap();
            store
                .append_message(
                    &room,
                    "alice",
                    RoomParticipantKind::Human,
                    RoomMessageKind::Message,
                    &format!("OVERSIZED_SENTINEL{}", "x".repeat(600_000)),
                    chrono::Utc::now(),
                )
                .unwrap();
            store
                .authority_enroll(*alice_pin.as_bytes(), "nodekey:alice", 1, "alice")
                .unwrap()
        };
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = tcp.local_addr().unwrap();
        let listener = crate::room_tls::RoomTlsListener::new(tcp, bob);
        let app = Router::new()
            .route("/v1/rooms/persistent/{key}/events", get(events))
            .with_state(state)
            .layer(Extension(enrollment));
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<RoomConnectionInfo>(),
            )
            .await
            .unwrap();
        });
        let mut client = alice
            .connect(
                TcpStream::connect(address).await.unwrap(),
                "ocean-room.test".into(),
                &bob_pin,
            )
            .await
            .unwrap();
        client.write_all(b"GET /v1/rooms/persistent/oversized/events HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await.unwrap();
        let mut response = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            client.read_to_end(&mut response),
        )
        .await
        .unwrap()
        .unwrap();
        let response = String::from_utf8(response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200"));
        assert!(!response.contains("OVERSIZED_SENTINEL") && !response.contains("room_message"));
        server.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unrelated_room_wake_does_not_query_the_store() {
        let (_dir, alice, bob, alice_pin, bob_pin) = crate::room_tls::tests::fixture();
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let path = temp.path().join("wake.db");
        let room = RoomKey::new("shared");
        let (enrollment, message) = {
            let mut store = ocean_store::SqliteRoomStore::open(&path).unwrap();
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
                .configure_room_replication(&room, "nodekey:bob", true)
                .unwrap();
            let enrollment = store
                .authority_enroll(*alice_pin.as_bytes(), "nodekey:alice", 1, "alice")
                .unwrap();
            let message = store.transcript(&room, None).unwrap().remove(0);
            *state.rooms.lock().unwrap() = store;
            (enrollment, message)
        };
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = tcp.local_addr().unwrap();
        let listener = crate::room_tls::RoomTlsListener::new(tcp, bob);
        let app = Router::new()
            .route("/v1/rooms/persistent/{key}/events", get(events))
            .with_state(state.clone())
            .layer(Extension(enrollment));
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<RoomConnectionInfo>(),
            )
            .await
            .unwrap();
        });
        let mut client = alice
            .connect(
                TcpStream::connect(address).await.unwrap(),
                "ocean-room.test".into(),
                &bob_pin,
            )
            .await
            .unwrap();
        client
            .write_all(
                b"GET /v1/rooms/persistent/shared/events HTTP/1.1\r\nHost: localhost\r\n\r\n",
            )
            .await
            .unwrap();
        let mut output = Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            let mut buf = [0; 2048];
            while !String::from_utf8_lossy(&output).contains("room_message") {
                let n = client.read(&mut buf).await.unwrap();
                assert!(n > 0);
                output.extend_from_slice(&buf[..n]);
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        // Hold a SQLite writer lock. An unnecessary catch-up query would block
        // under the shared store mutex, which lets this test observe it.
        let blocker = rusqlite::Connection::open(&path).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        crate::persistent_rooms::publish_room_wake(&state, &RoomKey::new("other"), &message);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(
            state.rooms.try_lock().is_ok(),
            "unrelated wake queried the store"
        );
        crate::persistent_rooms::publish_room_wake(&state, &room, &message);
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while state.rooms.try_lock().is_ok() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("matching wake did not query the store");
        blocker.execute_batch("COMMIT").unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn real_room_router_derives_identity_from_accepted_tls_connection() {
        let (_tls_dir, alice, bob, alice_pin, bob_pin) = crate::room_tls::tests::fixture();
        let tmp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&tmp);
        let room = RoomKey::new("shared");
        {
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
                .unwrap();
        }
        let auth = crate::tailnet::RoomAuth::new(
            std::sync::Arc::new(crate::tailnet::TailscaleLocalApi::from_config()),
            vec![],
            state.rooms.clone(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let listener = crate::room_tls::RoomTlsListener::new(listener, bob);
        // The real Room router and authorization middleware run on a real TLS
        // listener. Loopback is enabled only in this test fixture; production's
        // remote listener still has its separate source and admission holds.
        let app = crate::room_routes()
            .route_layer(axum::middleware::from_fn(crate::tailnet::authorize))
            .with_state(state.clone())
            .layer(Extension(auth))
            .layer(axum::middleware::from_fn(
                crate::room_tls::attach_socket_info,
            ));
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<RoomConnectionInfo>(),
            )
            .await
            .unwrap();
        });
        let alice_ref = &alice;
        let bob_pin_ref = &bob_pin;
        let request = |path: &'static str| async move {
            let mut client = alice_ref
                .connect(
                    TcpStream::connect(address).await.unwrap(),
                    "ocean-room.test".into(),
                    bob_pin_ref,
                )
                .await
                .unwrap();
            let raw =
                format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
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
        };
        let identity = request("/v1/me").await;
        assert!(identity.starts_with("HTTP/1.1 200"));
        assert!(identity.contains("\"participant_id\":\"alice\""));
        assert!(request("/v1/rooms/persistent/shared/events")
            .await
            .starts_with("HTTP/1.1 403"));
        // An idle connection established before revocation must not regain
        // authority if the operator attempts to enroll that certificate again.
        let mut old_connection = alice
            .connect(
                TcpStream::connect(address).await.unwrap(),
                "ocean-room.test".into(),
                &bob_pin,
            )
            .await
            .unwrap();
        state
            .rooms
            .lock()
            .unwrap()
            .authority_begin_revoke(alice_pin.as_bytes())
            .unwrap();
        state
            .rooms
            .lock()
            .unwrap()
            .authority_revoke(alice_pin.as_bytes())
            .unwrap();
        assert!(state
            .rooms
            .lock()
            .unwrap()
            .authority_enroll(*alice_pin.as_bytes(), "nodekey:alice", 1, "alice")
            .is_err());
        old_connection
            .write_all(b"GET /v1/me HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut old_response = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            old_connection.read_to_end(&mut old_response),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(String::from_utf8(old_response)
            .unwrap()
            .starts_with("HTTP/1.1 401"));
        assert!(request("/v1/me").await.starts_with("HTTP/1.1 401"));
        server.abort();
    }
}
