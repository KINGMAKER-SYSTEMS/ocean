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
use tokio_stream::StreamExt;

use crate::{
    persistent_rooms::{
        projected_room_message, room_events, room_events_error, room_message_tail, room_resume_seq,
        RoomEventsQuery,
    },
    room_tls::RoomConnectionInfo,
    AppState, SSE_KEEPALIVE_INTERVAL,
};

fn current_authority(state: &AppState, room: &RoomKey, enrollment: &AuthorityEnrollment) -> bool {
    let Ok(store) = state.rooms.lock() else {
        return false;
    };
    matches!(store.room_replication_config(room), Ok(Some((_, true))))
        && store
            .authority_lookup(&enrollment.certificate_sha256)
            .ok()
            .flatten()
            .as_ref()
            == Some(enrollment)
        && store
            .authority_room_member(room, &enrollment.member_id)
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
    let hints = state.room_wakes.subscribe();
    let source = room_message_tail(state.clone(), room.clone(), resume, hints, None).map(
        |message| -> Result<Event, Infallible> {
            let seq = message.seq.to_string();
            let data = serde_json::to_string(&projected_room_message(message))
                .expect("RoomMessage serializable");
            Ok(Event::default().id(seq).event("room_message").data(data))
        },
    );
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
    use ocean_core::{RoomParticipant, RoomParticipantKind};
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
        let read = tokio::time::timeout(std::time::Duration::from_secs(2), client.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert!(std::str::from_utf8(&buf[..read])
            .unwrap()
            .starts_with("HTTP/1.1 200"));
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
