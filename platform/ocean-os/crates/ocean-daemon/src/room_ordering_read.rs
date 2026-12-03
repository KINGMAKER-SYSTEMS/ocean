//! Bounded member-safe ordering-room opens and transcript pages.
use crate::{
    persistent_rooms::{room_get, room_transcript, with_rooms, TranscriptQuery},
    room_tls::RoomConnectionInfo,
    tailnet::PeerIdentity,
    AppState,
};
use axum::{
    extract::{ConnectInfo, Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Extension,
};
use hyper::body::Bytes;
use ocean_core::RoomKey;
use ocean_store::AuthorityEnrollment;
use serde_json::json;
use std::convert::Infallible;

pub(crate) async fn get(
    State(state): State<AppState>,
    peer: Option<Extension<PeerIdentity>>,
    enrollment: Option<Extension<AuthorityEnrollment>>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
    Path(key): Path<String>,
) -> Response {
    let Some(Extension(enrollment)) = enrollment else {
        return room_get(State(state), Path(key)).await.into_response();
    };
    read(state, peer, enrollment, connection, key, None, None, true).await
}

pub(crate) async fn transcript(
    State(state): State<AppState>,
    peer: Option<Extension<PeerIdentity>>,
    enrollment: Option<Extension<AuthorityEnrollment>>,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
    Path(key): Path<String>,
    Query(query): Query<TranscriptQuery>,
) -> Response {
    let Some(Extension(enrollment)) = enrollment else {
        return room_transcript(State(state), Path(key), Query(query))
            .await
            .into_response();
    };
    read(
        state,
        peer,
        enrollment,
        connection,
        key,
        query.after_seq,
        query.limit,
        false,
    )
    .await
}

async fn read(
    state: AppState,
    peer: Option<Extension<PeerIdentity>>,
    enrollment: AuthorityEnrollment,
    connection: Option<Extension<ConnectInfo<RoomConnectionInfo>>>,
    raw_key: String,
    after: Option<u64>,
    requested_limit: Option<usize>,
    open: bool,
) -> Response {
    let (Some(Extension(peer)), Some(Extension(ConnectInfo(connection)))) = (peer, connection)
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
        || raw_key.is_empty()
        || raw_key.trim() != raw_key
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let room = RoomKey::new(raw_key);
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
    let page = with_rooms(&state, |store| {
        store.ordering_room_page_bound(&room, &enrollment, after)
    });
    let Ok(mut page) = page else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let requested = requested_limit.unwrap_or(32).clamp(1, 32);
    if page.messages.len() > requested {
        page.messages.truncate(requested);
        page.has_more = true;
        page.next_seq = page.messages.last().map(|message| message.seq);
    }
    let messages = match page
        .messages
        .into_iter()
        .map(crate::room_replication::projected_replication_message)
        .collect::<anyhow::Result<Vec<_>>>()
    {
        Ok(messages) => messages,
        Err(_) => return StatusCode::CONFLICT.into_response(),
    };
    let value = if open {
        json!({"ok":true,"room":page.room,"transcript":messages,"has_more":page.has_more,"next_seq":page.next_seq,"access":{"state":"local"}})
    } else {
        json!({"ok":true,"closed":false,"transcript":messages,"has_more":page.has_more,"next_seq":page.next_seq})
    };
    let Ok(bytes) = serde_json::to_vec(&value) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if bytes.len() > 4 * 1024 * 1024 {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let source = tokio_stream::iter([Ok::<_, Infallible>(Bytes::from(bytes))]);
    let body = crate::room_permit::guarded_stream(source, permit, move || {
        with_rooms(&state, |store| {
            store.ordering_live_authority(&room, &enrollment)
        })
        .unwrap_or(false)
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CACHE_CONTROL, "no-store")
        .body(axum::body::Body::from_stream(body))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use axum::{routing::get as route_get, Router};
    use ocean_core::{RoomMessageKind, RoomParticipant, RoomParticipantKind};
    use ocean_store::RoomStore;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn real_tls_open_and_pages_hide_local_data_and_preserve_continuation() {
        let (_dir, alice, bob, alice_pin, bob_pin) = crate::room_tls::tests::fixture();
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let room = RoomKey::new("shared");
        let enrollment = {
            let mut store = state.rooms.lock().unwrap();
            store
                .create_in_workspace(
                    room.clone(),
                    "Shared",
                    Some("/PRIVATE_WORKSPACE".into()),
                    None,
                    chrono::Utc::now(),
                )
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
            store.append_message_threaded(&room, "system", RoomParticipantKind::System, RoomMessageKind::System,
                r#"{"type":"room.agent.authority","operator_principal":"PRIVATE_AUDIT","decision_id":"PRIVATE_DECISION"}"#,
                chrono::Utc::now(), None, Some("PRIVATE_SESSION")).unwrap();
            for index in 0..40 {
                store
                    .append_message(
                        &room,
                        "alice",
                        RoomParticipantKind::Human,
                        RoomMessageKind::Message,
                        &format!("row-{index}:{}", "x".repeat(20_000)),
                        chrono::Utc::now(),
                    )
                    .unwrap();
            }
            store
                .authority_enroll(*alice_pin.as_bytes(), "nodekey:alice", 1, "alice")
                .unwrap()
        };
        let peer = PeerIdentity {
            node_key: enrollment.node_key.clone(),
            user_id: enrollment.user_id,
            member_id: enrollment.member_id.clone(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let listener = crate::room_tls::RoomTlsListener::new(listener, bob);
        let app = Router::new()
            .route("/v1/rooms/persistent/{key}", route_get(get))
            .route(
                "/v1/rooms/persistent/{key}/transcript",
                route_get(transcript),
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
        let request = |path: String| {
            let tls = &alice;
            let pin = &bob_pin;
            async move {
                let mut client = tls
                    .connect(
                        tokio::net::TcpStream::connect(address).await.unwrap(),
                        "ocean-room.test".into(),
                        pin,
                    )
                    .await
                    .unwrap();
                client
                    .write_all(
                        format!(
                            "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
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
        let response = request("/v1/rooms/persistent/shared".into()).await;
        assert!(
            response.starts_with("HTTP/1.1 200")
                && response.contains("[room agent authority audit]")
        );
        for secret in [
            "PRIVATE_WORKSPACE",
            "PRIVATE_AUDIT",
            "PRIVATE_DECISION",
            "PRIVATE_SESSION",
        ] {
            assert!(!response.contains(secret));
        }
        assert!(response.contains("\"has_more\":true"));
        let cursor: u64 = response
            .split("\"next_seq\":")
            .nth(1)
            .unwrap()
            .chars()
            .take_while(|ch| ch.is_ascii_digit())
            .collect::<String>()
            .parse()
            .unwrap();
        let page = request(format!(
            "/v1/rooms/persistent/shared/transcript?after_seq={cursor}&limit=1"
        ))
        .await;
        assert!(page.starts_with("HTTP/1.1 200") && page.contains("\"has_more\":true"));
        assert!(page.contains(&format!("\"seq\":{}", cursor + 1)));
        state
            .rooms
            .lock()
            .unwrap()
            .authority_begin_revoke(alice_pin.as_bytes())
            .unwrap();
        assert!(request("/v1/rooms/persistent/shared".into())
            .await
            .starts_with("HTTP/1.1 403"));
        server.abort();
    }
}
