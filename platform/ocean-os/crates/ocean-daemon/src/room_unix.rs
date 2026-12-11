//! Test-only experiment: kernel peer UID plus end-to-end mTLS. Production
//! admission remains closed until pathname custody and worker isolation are
//! proven; this module must not be used as a startup listener.
#![allow(dead_code)]

use anyhow::{ensure, Context};
use axum::{
    extract::{ConnectInfo, FromRequestParts, MatchedPath, Path as AxumPath, Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::{collections::HashMap, os::unix::fs::MetadataExt, path::Path, sync::Arc};
use tokio::net::{UnixListener, UnixStream};

use crate::{
    room_tls::{CertificatePin, ConnectionCloser, RoomConnectionInfo, RoomTls},
    tailnet::{PeerIdentity, PeerProvider},
    AppState,
};

#[derive(Clone, Debug)]
pub(crate) struct LocalRoomConnection {
    uid: u32,
    certificate: CertificatePin,
    closer: Arc<ConnectionCloser>,
}

#[cfg(test)]
#[derive(Clone)]
struct TestLocalIdentity(crate::tailnet::ObservedPeer);

pub(crate) struct LocalRoomIo {
    stream: tokio_rustls::server::TlsStream<UnixStream>,
    closer: Arc<ConnectionCloser>,
}
impl Drop for LocalRoomIo {
    fn drop(&mut self) {
        self.closer.finish();
    }
}
impl tokio::io::AsyncRead for LocalRoomIo {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}
impl tokio::io::AsyncWrite for LocalRoomIo {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.stream).poll_write(cx, buf)
    }
    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

pub(crate) struct LocalRoomListener {
    listener: UnixListener,
    tls: RoomTls,
    handshakes: tokio::task::JoinSet<Option<(LocalRoomIo, LocalRoomConnection)>>,
}

impl LocalRoomListener {
    /// Test fixture only. Never modify permissions or unlink any pathname,
    /// including stale sockets. Parent verification is not descriptor-bound
    /// and does not justify production admission.
    pub(crate) async fn bind(path: &Path, tls: RoomTls) -> anyhow::Result<Self> {
        let parent = path.parent().context("local room socket needs a parent")?;
        let name = path.file_name().context("local room socket needs a name")?;
        ensure!(!name.is_empty(), "invalid local room socket name");
        let meta = std::fs::symlink_metadata(parent)?;
        let uid = unsafe { libc::geteuid() };
        ensure!(
            meta.is_dir()
                && !meta.file_type().is_symlink()
                && meta.uid() == uid
                && meta.mode() & 0o077 == 0,
            "local room socket directory must be owner-only"
        );
        let listener = UnixListener::bind(path)?;
        Ok(Self {
            listener,
            tls,
            handshakes: tokio::task::JoinSet::new(),
        })
    }
}
impl axum::serve::Listener for LocalRoomListener {
    type Io = LocalRoomIo;
    type Addr = LocalRoomConnection;
    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            tokio::select! {
                accepted = self.listener.accept(), if self.handshakes.len() < 64 => if let Ok((socket, _)) = accepted {
                    let tls = self.tls.clone();
                    self.handshakes.spawn(async move {
                        let uid = socket.peer_cred().ok()?.uid();
                        if uid != unsafe { libc::geteuid() } { return None; }
                        let (stream, certificate) = tls.accept(socket).await.ok()?;
                        let closer = Arc::new(ConnectionCloser::capture_unix(stream.get_ref().0).ok()?);
                        closer.activate().ok()?;
                        Some((LocalRoomIo { stream, closer: closer.clone() }, LocalRoomConnection { uid, certificate, closer }))
                    });
                },
                finished = self.handshakes.join_next(), if !self.handshakes.is_empty() => {
                    if let Some(Ok(Some(connection))) = finished { return connection; }
                }
            }
        }
    }
    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "local room listener has no peer",
        ))
    }
}
impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, LocalRoomListener>>
    for LocalRoomConnection
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, LocalRoomListener>) -> Self {
        stream.remote_addr().clone()
    }
}

/// Authenticate the actual Unix peer and its TLS leaf on every request. The
/// local Tailscale identity comes from LocalAPI, never request headers. Every
/// admitted route retains its ordinary socket-lifetime authorization fence.
pub(crate) async fn authorize(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(ConnectInfo(info)) = request
        .extensions()
        .get::<ConnectInfo<LocalRoomConnection>>()
        .cloned()
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if info.uid != unsafe { libc::geteuid() }
        || [
            axum::http::header::ORIGIN,
            axum::http::header::COOKIE,
            axum::http::header::REFERER,
        ]
        .iter()
        .any(|header| request.headers().contains_key(header))
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let matched = request
        .extensions()
        .get::<MatchedPath>()
        .map(|path| path.as_str())
        .unwrap_or("");
    if !crate::remote_room_route_allowed(request.method(), matched) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let (mut parts, body) = request.into_parts();
    let params = AxumPath::<HashMap<String, String>>::from_request_parts(&mut parts, &())
        .await
        .ok()
        .map(|AxumPath(params)| params)
        .unwrap_or_default();
    request = Request::from_parts(parts, body);
    let Some(key) = params
        .get("key")
        .filter(|key| !key.is_empty() && key.trim() == *key)
    else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Some(enrollment) = state.rooms.lock().ok().and_then(|store| {
        if !store.has_multiplayer_exclusive_ownership() {
            return None;
        }
        let enrollment = store
            .authority_lookup(info.certificate.as_bytes())
            .ok()
            .flatten()?;
        store
            .ordering_live_authority(&ocean_core::RoomKey::new(key), &enrollment)
            .ok()
            .filter(|valid| *valid)?;
        Some(enrollment)
    }) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    #[cfg(test)]
    let test_local = request.extensions().get::<TestLocalIdentity>().cloned();
    #[cfg(test)]
    let local = if let Some(TestLocalIdentity(peer)) = test_local {
        Ok(peer)
    } else {
        crate::tailnet::TailscaleLocalApi::from_config()
            .identify(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
    };
    #[cfg(not(test))]
    let local = crate::tailnet::TailscaleLocalApi::from_config()
        .identify(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
        .await;
    if !local.ok().is_some_and(|peer| {
        peer.node_key == enrollment.node_key && peer.user_id == enrollment.user_id
    }) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    request.extensions_mut().insert(PeerIdentity {
        node_key: enrollment.node_key.clone(),
        user_id: enrollment.user_id,
        member_id: enrollment.member_id.clone(),
    });
    request.extensions_mut().insert(enrollment);
    request
        .extensions_mut()
        .insert(ConnectInfo(RoomConnectionInfo {
            remote: std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
            certificate: Some(info.certificate),
            closer: Some(info.closer),
        }));
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Extension, Router};
    use ocean_core::{RoomKey, RoomParticipant, RoomParticipantKind};
    use ocean_store::{RoomStore, SqliteRoomStore};
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn direct_unix_mtls_enforces_owner_pin_membership_and_revocation() {
        let (_tls_dir, alice, bob, alice_pin, bob_pin) = crate::room_tls::tests::fixture();
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut state = crate::tests::fake_convene_state(&dir);
        state.rooms = Arc::new(std::sync::Mutex::new(
            SqliteRoomStore::open_multiplayer_exclusive(dir.path().join("rooms-unix.db")).unwrap(),
        ));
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
                .configure_room_replication(&room, "nodekey:alice", true)
                .unwrap();
            store
                .authority_enroll(*alice_pin.as_bytes(), "nodekey:alice", 7, "alice")
                .unwrap();
        }
        let path = dir.path().join("room.sock");
        let listener = LocalRoomListener::bind(&path, bob.clone()).await.unwrap();
        assert!(LocalRoomListener::bind(&path, bob.clone()).await.is_err());
        let app = Router::new()
            .route(
                "/v1/rooms/persistent/{key}/replication/transcript",
                get(crate::room_replica_conduit::transcript_dispatch),
            )
            .route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                authorize,
            ))
            .layer(Extension(TestLocalIdentity(crate::tailnet::ObservedPeer {
                node_key: "nodekey:alice".into(),
                user_id: 7,
            })))
            .with_state(state.clone());
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<LocalRoomConnection>(),
            )
            .await
            .unwrap();
        });
        async fn request(
            path: &Path,
            client: &RoomTls,
            server_pin: &CertificatePin,
            origin: bool,
        ) -> String {
            let stream = UnixStream::connect(path).await.unwrap();
            assert_eq!(stream.peer_cred().unwrap().uid(), unsafe {
                libc::geteuid()
            });
            let mut stream = client
                .connect(stream, "ocean-room.test".into(), server_pin)
                .await
                .unwrap();
            let extra = if origin {
                "Origin: https://example.invalid\r\n"
            } else {
                ""
            };
            let wire = format!("GET /v1/rooms/persistent/shared/replication/transcript HTTP/1.1\r\nHost: localhost\r\n{extra}Connection: close\r\n\r\n");
            stream.write_all(wire.as_bytes()).await.unwrap();
            let mut response = Vec::new();
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                stream.read_to_end(&mut response),
            )
            .await
            .unwrap()
            .unwrap();
            String::from_utf8(response).unwrap()
        }
        assert!(request(&path, &alice, &bob_pin, false)
            .await
            .starts_with("HTTP/1.1 200"));
        assert!(request(&path, &alice, &bob_pin, true)
            .await
            .starts_with("HTTP/1.1 401"));
        assert!(request(&path, &bob, &bob_pin, false)
            .await
            .starts_with("HTTP/1.1 403"));
        assert!(state
            .rooms
            .lock()
            .unwrap()
            .authority_begin_revoke(alice_pin.as_bytes())
            .unwrap());
        assert!(request(&path, &alice, &bob_pin, false)
            .await
            .starts_with("HTTP/1.1 403"));
        server.abort();
        let _ = server.await;
        assert!(path.exists());
        assert!(LocalRoomListener::bind(&path, bob.clone()).await.is_err());
        let other = dir.path().join("occupied");
        std::fs::write(&other, b"not a socket").unwrap();
        assert!(LocalRoomListener::bind(&other, bob).await.is_err());
        assert_eq!(std::fs::read(&other).unwrap(), b"not a socket");
    }
}
