//! Tailnet connection authentication. Forwarded HTTP headers are never identity.
use async_trait::async_trait;
use axum::{
    extract::{ConnectInfo, FromRequestParts, MatchedPath, Path, Request},
    http::{Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use ocean_core::{RoomKey, RoomParticipantKind};
use ocean_store::RoomStore;
use serde::Deserialize;
use serde_json::json;
use std::{collections::HashMap, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

#[derive(Clone, Debug)]
pub(crate) struct PeerIdentity {
    pub(crate) node_key: String,
    pub(crate) user_id: u64,
    pub(crate) member_id: String,
}

#[derive(Clone, Debug)]
pub(crate) struct ObservedPeer {
    pub(crate) node_key: String,
    pub(crate) user_id: u64,
}

#[async_trait]
pub(crate) trait PeerProvider: Send + Sync {
    async fn identify(&self, remote: SocketAddr) -> anyhow::Result<ObservedPeer>;
    // WhoIs currently maps the address through the *current* netmap, not the
    // node key that authenticated an established TCP flow. A provider must
    // prove that stronger property before remote room access can be enabled.
    fn verifies_connection_binding(&self) -> bool {
        false
    }
}

/// Tailscale's local socket is the trust anchor; the client never chooses it.
pub(crate) struct TailscaleLocalApi {
    socket: PathBuf,
    use_macos_cli: bool,
}
impl TailscaleLocalApi {
    #[cfg(test)]
    pub(crate) fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            use_macos_cli: false,
        }
    }
    pub(crate) fn from_config() -> Self {
        let socket = std::env::var_os("OCEAN_TAILSCALE_SOCKET")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/var/run/tailscale/tailscaled.sock"));
        let use_macos_cli = cfg!(target_os = "macos")
            && std::env::var_os("OCEAN_TAILSCALE_SOCKET").is_none()
            && !socket.exists();
        Self {
            socket,
            use_macos_cli,
        }
    }

    pub(crate) async fn local_api(&self, path: &str) -> anyhow::Result<serde_json::Value> {
        #[cfg(target_os = "macos")]
        if self.use_macos_cli {
            // The official CLI owns macOS same-user-proof discovery. Never
            // request or log local credentials, and do not invoke a shell.
            let cli = ["/opt/homebrew/bin/tailscale", "/usr/local/bin/tailscale"]
                .into_iter()
                .find(|p| std::path::Path::new(p).is_file())
                .ok_or_else(|| anyhow::anyhow!("Tailscale CLI unavailable"))?;
            let output = tokio::time::timeout(
                Duration::from_secs(10),
                tokio::process::Command::new(cli)
                    .args(["debug", "localapi", path])
                    .kill_on_drop(true)
                    .output(),
            )
            .await??;
            anyhow::ensure!(
                output.status.success() && output.stdout.len() <= 1024 * 1024,
                "Tailscale LocalAPI unavailable"
            );
            return Ok(serde_json::from_slice(&output.stdout)?);
        }
        #[cfg(unix)]
        {
            let _ = self.use_macos_cli;
            let client = reqwest::Client::builder()
                .unix_socket(self.socket.clone())
                .timeout(Duration::from_secs(3))
                .build()?;
            return Ok(client
                .get(format!("http://local-tailscaled.sock{path}"))
                .header("Sec-Tailscale", "localapi")
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?);
        }
        #[cfg(not(unix))]
        anyhow::bail!("Tailscale LocalAPI unsupported on this platform")
    }
}
#[async_trait]
impl PeerProvider for TailscaleLocalApi {
    async fn identify(&self, remote: SocketAddr) -> anyhow::Result<ObservedPeer> {
        #[cfg(unix)]
        {
            let local = remote.ip().is_loopback();
            let path = if local {
                "/localapi/v0/status?peers=false".to_owned()
            } else {
                let mut url =
                    reqwest::Url::parse("http://local-tailscaled.sock/localapi/v0/whois")?;
                url.query_pairs_mut()
                    .append_pair("addr", &remote.to_string())
                    .append_pair("proto", "tcp");
                format!("{}?{}", url.path(), url.query().unwrap_or_default())
            };
            let value = self.local_api(&path).await?;
            if local && value["BackendState"].as_str() != Some("Running") {
                anyhow::bail!("Tailscale is not running");
            }
            let (key, user) = if local {
                (&value["Self"]["PublicKey"], &value["Self"]["UserID"])
            } else {
                if value["Node"]["User"].as_u64() != value["UserProfile"]["ID"].as_u64() {
                    anyhow::bail!("node and user mismatch");
                }
                (&value["Node"]["Key"], &value["UserProfile"]["ID"])
            };
            let node_key = key
                .as_str()
                .filter(|s| s.starts_with("nodekey:") && s.len() > 8)
                .ok_or_else(|| anyhow::anyhow!("missing node key"))?
                .to_owned();
            let user_id = user
                .as_u64()
                .filter(|id| *id != 0)
                .ok_or_else(|| anyhow::anyhow!("missing user identity"))?;
            Ok(ObservedPeer { node_key, user_id })
        }
        #[cfg(not(unix))]
        {
            let _ = (&self.socket, remote);
            anyhow::bail!("Tailscale LocalAPI socket is unsupported on this platform")
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Enrollment {
    pub(crate) node_key: String,
    pub(crate) user_id: u64,
    pub(crate) member_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnrollmentFile {
    #[serde(default)]
    nodes: Vec<Enrollment>,
}

#[derive(Clone)]
enum EnrollmentSource {
    #[cfg(test)]
    Fixed(Arc<Vec<Enrollment>>),
    File(PathBuf),
}

#[derive(Clone)]
pub(crate) struct RoomAuth {
    provider: Arc<dyn PeerProvider>,
    enrollments: EnrollmentSource,
    rooms: crate::persistent_rooms::RoomStoreHandle,
    allow_local_clients: bool,
    require_local_session: bool,
    local_session_secret: Option<Arc<str>>,
}
impl RoomAuth {
    #[cfg(test)]
    pub(crate) fn new(
        provider: Arc<dyn PeerProvider>,
        enrollments: Vec<Enrollment>,
        rooms: crate::persistent_rooms::RoomStoreHandle,
    ) -> Self {
        Self {
            provider,
            enrollments: EnrollmentSource::Fixed(Arc::new(enrollments)),
            rooms,
            allow_local_clients: true,
            require_local_session: false,
            local_session_secret: None,
        }
    }
    pub(crate) fn from_config(
        config: &std::path::Path,
        rooms: crate::persistent_rooms::RoomStoreHandle,
    ) -> Self {
        let mut auth = Self {
            provider: Arc::new(TailscaleLocalApi::from_config()),
            enrollments: EnrollmentSource::File(config.join("tailnet.toml")),
            rooms,
            allow_local_clients: false,
            require_local_session: false,
            local_session_secret: None,
        };
        // This opt-in is only for direct machine-local clients. A reverse proxy
        // destroys the TCP peer identity and must never forward requests here.
        auth.allow_local_clients = std::env::var("OCEAN_ROOM_LOCAL_CLIENTS").as_deref() == Ok("1");
        // Address-only legacy local access is not multiplayer authority. When
        // the daemon is configured for multiplayer, disable that compatibility
        // path entirely unless the scoped session mode is selected below.
        let multiplayer_configured = config.join("room-replicas.toml").exists()
            || std::env::var_os("OCEAN_ROOM_BIND").is_some();
        if let Some(mode) = std::env::var_os("OCEAN_ROOM_LOCAL_SESSION") {
            auth.require_local_session = true;
            if mode == "1" {
                auth.local_session_secret =
                    crate::room_operator::read_or_create_key(&config.join("room-session.key"))
                        .ok()
                        .map(Arc::from);
            }
        }
        if multiplayer_configured && !auth.require_local_session {
            auth.allow_local_clients = false;
        }
        auth
    }
    fn local_session_authorized(&self, headers: &axum::http::HeaderMap) -> bool {
        if !self.require_local_session {
            return true;
        }
        if headers.contains_key(axum::http::header::COOKIE)
            || headers.contains_key(axum::http::header::ORIGIN)
            || headers.contains_key(axum::http::header::REFERER)
        {
            return false;
        }
        let Some(expected) = self.local_session_secret.as_deref() else {
            return false;
        };
        let mut supplied = headers.get_all("x-ocean-room-session").iter();
        let Some(value) = supplied.next().and_then(|v| v.to_str().ok()) else {
            return false;
        };
        supplied.next().is_none()
            && crate::room_operator::constant_time_eq(value.as_bytes(), expected.as_bytes())
    }
    // Read the whole policy for every admission; missing or partially written
    // files deny access. Operators should publish changes using atomic rename.
    fn enrollment_snapshot(&self) -> Option<Arc<Vec<Enrollment>>> {
        match &self.enrollments {
            #[cfg(test)]
            EnrollmentSource::Fixed(items) => Some(items.clone()),
            EnrollmentSource::File(path) => {
                let data = std::fs::read_to_string(path).ok()?;
                let file: EnrollmentFile = toml::from_str(&data).ok()?;
                Some(Arc::new(file.nodes))
            }
        }
    }
    pub(crate) async fn resolve(&self, remote: SocketAddr) -> Option<PeerIdentity> {
        let peer = self.provider.identify(remote).await.ok()?;
        let enrollments = self.enrollment_snapshot()?;
        let mut matched = enrollments.iter().filter(|e| {
            e.node_key == peer.node_key
                && e.user_id == peer.user_id
                && !e.member_id.trim().is_empty()
        });
        let item = matched.next()?;
        if matched.next().is_some() {
            return None;
        }
        Some(PeerIdentity {
            node_key: peer.node_key,
            user_id: peer.user_id,
            member_id: item.member_id.clone(),
        })
    }
    /// Resolve only a certificate obtained from the accepted TLS stream.
    /// This lookup alone is not an authorization decision: the generation and
    /// roster must be rechecked in the operation's transaction or delivery.
    fn resolve_bound_certificate(
        &self,
        certificate: &crate::room_tls::CertificatePin,
    ) -> Option<ocean_store::AuthorityEnrollment> {
        self.rooms
            .lock()
            .ok()?
            .authority_lookup(certificate.as_bytes())
            .ok()
            .flatten()
    }
    // A replica's persisted roster is only a bootstrap snapshot until the
    // ordering node supplies authoritative roster sync and freshness checks.
    // Never use it to authorize a request, including read/list requests.
    fn locally_authoritative(store: &ocean_store::SqliteRoomStore, key: &RoomKey) -> bool {
        matches!(
            store.room_replication_config(key),
            Ok(None) | Ok(Some((_, true)))
        )
    }
    fn has_room(&self, member: &str, key: &str, legacy_local: bool) -> bool {
        let Ok(store) = self.rooms.lock() else {
            return false;
        };
        let key = RoomKey::new(key.trim());
        if !Self::locally_authoritative(&store, &key)
            || (legacy_local && !matches!(store.room_replication_config(&key), Ok(None)))
        {
            return false;
        }
        store.authority_room_member(&key, member).unwrap_or(false)
    }
    fn all_rooms_belong_to(&self, member: &str, legacy_local: bool) -> bool {
        let Ok(store) = self.rooms.lock() else {
            return false;
        };
        let mut cursor = None;
        loop {
            let Ok(page) = store.list_page(cursor.as_deref(), None) else {
                return false;
            };
            if page.rooms.iter().any(|r| {
                !Self::locally_authoritative(&store, &r.id)
                    || (legacy_local && !matches!(store.room_replication_config(&r.id), Ok(None)))
                    || !store.authority_room_member(&r.id, member).unwrap_or(false)
            }) {
                return false;
            }
            if !page.has_more {
                return true;
            }
            if page.next_cursor == cursor || page.next_cursor.is_none() {
                return false;
            }
            cursor = page.next_cursor;
        }
    }
}
fn denied(status: StatusCode) -> Response {
    (
        status,
        Json(json!({"ok":false,"error":"room_access_denied"})),
    )
        .into_response()
}

/// Applied only to the real room router; a connection address must be supplied by Axum.
pub(crate) async fn authorize(
    auth: Option<axum::Extension<RoomAuth>>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(axum::Extension(auth)) = auth else {
        return denied(StatusCode::UNAUTHORIZED);
    };
    let Some(ConnectInfo(remote)) = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .copied()
    else {
        return denied(StatusCode::UNAUTHORIZED);
    };
    let tls_connection = request
        .extensions()
        .get::<ConnectInfo<crate::room_tls::RoomConnectionInfo>>();
    let mut bound = tls_connection
        .and_then(|info| info.0.certificate.as_ref())
        .and_then(|certificate| auth.resolve_bound_certificate(certificate));
    if tls_connection.is_some() && bound.is_none() {
        return denied(StatusCode::UNAUTHORIZED);
    }
    // Only a direct non-loopback mTLS connection may use the ordering
    // allowlist; the outer listener additionally refuses its own addresses.
    if !remote.ip().is_loopback() && tls_connection.is_some() {
        let Some(enrollment) = bound else {
            return denied(StatusCode::UNAUTHORIZED);
        };
        let matched = request
            .extensions()
            .get::<MatchedPath>()
            .map(|p| p.as_str())
            .unwrap_or("");
        if !crate::remote_room_route_allowed(request.method(), matched) {
            return denied(StatusCode::FORBIDDEN);
        }
        let (mut parts, body) = request.into_parts();
        let params = Path::<HashMap<String, String>>::from_request_parts(&mut parts, &())
            .await
            .ok()
            .map(|Path(params)| params)
            .unwrap_or_default();
        request = Request::from_parts(parts, body);
        let Some(key) = params
            .get("key")
            .filter(|key| !key.is_empty() && key.trim() == *key)
        else {
            return denied(StatusCode::FORBIDDEN);
        };
        let ordering = auth.rooms.lock().ok().is_some_and(|store| {
            store.has_multiplayer_exclusive_ownership()
                && matches!(
                    store.room_replication_config(&RoomKey::new(key)),
                    Ok(Some((_, true)))
                )
        });
        if !ordering {
            return denied(StatusCode::FORBIDDEN);
        }
        request.extensions_mut().insert(PeerIdentity {
            node_key: enrollment.node_key.clone(),
            user_id: enrollment.user_id,
            member_id: enrollment.member_id.clone(),
        });
        request.extensions_mut().insert(enrollment);
        return next.run(request).await;
    }
    if remote.ip().is_loopback()
        && (!auth.allow_local_clients || !auth.local_session_authorized(request.headers()))
    {
        return denied(StatusCode::UNAUTHORIZED);
    }
    if !remote.ip().is_loopback() && !auth.provider.verifies_connection_binding() {
        return denied(StatusCode::UNAUTHORIZED);
    }
    // For TLS, the principal comes from the certificate that authenticated
    // this exact connection, never from a later address mapping. The production
    // remote path stays denied until every handler and stream checks the
    // enrollment generation at delivery or commit.
    let peer = if let Some(enrollment) = &bound {
        PeerIdentity {
            node_key: enrollment.node_key.clone(),
            user_id: enrollment.user_id,
            member_id: enrollment.member_id.clone(),
        }
    } else if let Some(peer) = auth.resolve(remote).await {
        peer
    } else {
        return denied(StatusCode::UNAUTHORIZED);
    };
    if remote.ip().is_loopback() && auth.require_local_session && bound.is_none() {
        let enrollment = auth
            .rooms
            .lock()
            .ok()
            .and_then(|store| store.authority_lookup_node(&peer.node_key).ok().flatten());
        let Some(enrollment) = enrollment else {
            return denied(StatusCode::UNAUTHORIZED);
        };
        if enrollment.user_id != peer.user_id || enrollment.member_id != peer.member_id {
            return denied(StatusCode::UNAUTHORIZED);
        }
        bound = Some(enrollment);
    }
    // Scoped local sessions have authenticated a principal, but ordinary
    // Room reads and creation do not yet hold that principal's authority
    // through response delivery or the creation commit. Do not admit them
    // until both boundaries are fenced.
    if remote.ip().is_loopback() && auth.require_local_session {
        return denied(StatusCode::SERVICE_UNAVAILABLE);
    }
    let matched = request
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_default();
    let method = request.method().clone();
    if matched == "/v1/me" {
        if method == Method::GET {
            return Json(json!({"participant_id":peer.member_id,"display_name":peer.member_id}))
                .into_response();
        }
        return denied(StatusCode::FORBIDDEN);
    }
    let (mut parts, body) = request.into_parts();
    let params = Path::<HashMap<String, String>>::from_request_parts(&mut parts, &())
        .await
        .ok()
        .map(|Path(p)| p)
        .unwrap_or_default();
    request = Request::from_parts(parts, body);
    let legacy_local = remote.ip().is_loopback() && !auth.require_local_session;
    if let Some(key) = params.get("key") {
        if !auth.has_room(&peer.member_id, key, legacy_local) {
            return denied(StatusCode::FORBIDDEN);
        }
        // Legacy mutations derive authority or authors from the daemon owner;
        // do not expose them until their store transactions bind this caller.
        if matched.ends_with("/events")
            || matched.ends_with("/prefs")
            || matched.ends_with("/read-cursor")
            || (method != Method::GET
                && !matched.ends_with("/messages")
                && !matched.ends_with("/participants")
                && matched != "/v1/rooms/persistent/{key}/replication/submit"
                && matched != "/v1/rooms/persistent/{key}/work")
        {
            return denied(StatusCode::FORBIDDEN);
        }
    } else if matched == "/v1/rooms/persistent" && method == Method::GET {
        if !auth.all_rooms_belong_to(&peer.member_id, legacy_local) {
            return denied(StatusCode::FORBIDDEN);
        }
    } else if !(matched == "/v1/rooms/persistent" && method == Method::POST) {
        // Unscoped legacy routes cannot yet prove room membership.
        return denied(StatusCode::FORBIDDEN);
    }
    request.extensions_mut().insert(peer);
    if let Some(enrollment) = bound {
        request.extensions_mut().insert(enrollment);
    }
    next.run(request).await
}

pub(crate) async fn post_message(
    axum::extract::State(state): axum::extract::State<crate::AppState>,
    axum::Extension(peer): axum::Extension<PeerIdentity>,
    enrollment: Option<axum::Extension<ocean_store::AuthorityEnrollment>>,
    Path(key): Path<String>,
    Json(req): Json<crate::persistent_rooms::RoomMessageRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
    if req.author_kind != RoomParticipantKind::Human {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok":false,"error":"human_author_required"})),
        );
    }
    crate::persistent_rooms::room_post_message_bound(
        axum::extract::State(state),
        Path(key),
        Json(req),
        Some(&peer.member_id),
        enrollment.as_ref().map(|axum::Extension(item)| item),
    )
    .await
}

pub(crate) async fn create_room(
    axum::extract::State(state): axum::extract::State<crate::AppState>,
    axum::Extension(peer): axum::Extension<PeerIdentity>,
    Json(req): Json<crate::persistent_rooms::RoomCreateRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
    let creator = ocean_core::RoomParticipant {
        id: peer.member_id.clone(),
        kind: RoomParticipantKind::Human,
        display_name: peer.member_id,
    };
    crate::persistent_rooms::room_create_as(axum::extract::State(state), Json(req), Some(creator))
        .await
}

pub(crate) async fn admit_participant(
    axum::extract::State(state): axum::extract::State<crate::AppState>,
    axum::Extension(auth): axum::Extension<RoomAuth>,
    axum::Extension(peer): axum::Extension<PeerIdentity>,
    enrollment: Option<axum::Extension<ocean_store::AuthorityEnrollment>>,
    Path(key): Path<String>,
    Json(req): Json<crate::persistent_rooms::RoomJoinRequest>,
) -> (StatusCode, Json<serde_json::Value>) {
    if req.kind != RoomParticipantKind::Human {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok":false,"error":"human_admission_required"})),
        );
    }
    if (enrollment.is_none()
        && !auth
            .enrollment_snapshot()
            .is_some_and(|items| items.iter().any(|e| e.member_id == req.id)))
        || req.display_name.trim().is_empty()
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok":false,"error":"member_not_enrolled"})),
        );
    }
    let participant = ocean_core::RoomParticipant {
        id: req.id,
        display_name: req.display_name,
        kind: RoomParticipantKind::Human,
    };
    let key = RoomKey::new(key.trim());
    let result = state
        .room_authority_fence
        .revoke_all(|| {
            crate::persistent_rooms::with_rooms_handle(&state.rooms, |store| {
                match enrollment {
                    Some(axum::Extension(ref enrollment)) => store.admit_enrolled_human_bound(
                        &key,
                        participant,
                        chrono::Utc::now(),
                        enrollment,
                    ),
                    None => store.admit_enrolled_human(
                        &key,
                        &peer.member_id,
                        participant,
                        chrono::Utc::now(),
                    ),
                }
                .map_err(anyhow::Error::from)
            })
        })
        .await;
    match result {
        Ok((room, message)) => {
            crate::persistent_rooms::publish_room_wake(&state, &key, &message);
            (StatusCode::OK, Json(json!({"ok":true,"room":room.room})))
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"ok":false,"error":"room_admission_failed"})),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    struct Fake;
    #[async_trait]
    impl PeerProvider for Fake {
        fn verifies_connection_binding(&self) -> bool {
            true
        }
        async fn identify(&self, remote: SocketAddr) -> anyhow::Result<ObservedPeer> {
            let (node_key, user_id) = match remote.port() {
                1001 => ("nodekey:one", 1),
                1002 => ("nodekey:two", 2),
                _ => anyhow::bail!("unknown peer"),
            };
            Ok(ObservedPeer {
                node_key: node_key.into(),
                user_id,
            })
        }
    }
    fn request(method: Method, uri: &str, port: u16, body: &str) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "localhost")
            .header("content-type", "application/json")
            .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], port))))
            .body(Body::from(body.to_owned()))
            .unwrap()
    }
    #[tokio::test]
    async fn app_router_requires_enrolled_peer_and_room_membership() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let enrollment = vec![
            Enrollment {
                node_key: "nodekey:one".into(),
                user_id: 1,
                member_id: "alice".into(),
            },
            Enrollment {
                node_key: "nodekey:two".into(),
                user_id: 2,
                member_id: "bob".into(),
            },
        ];
        let auth = RoomAuth::new(Arc::new(Fake), enrollment, state.rooms.clone());
        let mut no_local = auth.clone();
        no_local.allow_local_clients = false;
        let refused = crate::app_router(
            crate::BrowserOrigins::default(),
            crate::AllowedHosts::default(),
        )
        .with_state(state.clone())
        .layer(axum::Extension(no_local))
        .oneshot(request(Method::GET, "/v1/me", 1001, ""))
        .await
        .unwrap();
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
        let app = crate::app_router(
            crate::BrowserOrigins::default(),
            crate::AllowedHosts::default(),
        )
        .with_state(state.clone())
        .layer(axum::Extension(auth));
        let res = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/v1/rooms/persistent",
                1001,
                r#"{"key":"room 1","name":"Room"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::CREATED);
        let res = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/v1/rooms/persistent/room%201/transcript",
                1002,
                "",
            ))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        let res = app
            .clone()
            .oneshot(request(
                Method::GET,
                "/v1/rooms/persistent/room%201/transcript",
                1003,
                "",
            ))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        let res = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/v1/rooms/persistent/room%201/participants",
                1001,
                r#"{"id":"bob","display_name":"Bob"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let res = app
            .clone()
            .oneshot(request(
                Method::POST,
                "/v1/rooms/persistent/room%201/messages",
                1002,
                r#"{"author_id":"alice","body":"hello"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::CREATED);
        let rooms = state.rooms.lock().unwrap();
        let transcript = rooms
            .get(&RoomKey::new("room 1"))
            .unwrap()
            .unwrap()
            .transcript;
        assert_eq!(transcript.last().unwrap().author_id, "bob");
        drop(rooms);
        let res = app
            .oneshot(request(
                Method::POST,
                "/v1/rooms/persistent/room%201/messages",
                1002,
                r#"{"author_kind":"bot","author_id":"bot","body":"forged"}"#,
            ))
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
    }
    #[tokio::test]
    async fn file_enrollment_changes_apply_without_restart_and_fail_closed() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let path = temp.path().join("tailnet.toml");
        let mut auth = RoomAuth::new(Arc::new(Fake), vec![], state.rooms.clone());
        auth.enrollments = EnrollmentSource::File(path.clone());
        let app = crate::app_router(
            crate::BrowserOrigins::default(),
            crate::AllowedHosts::default(),
        )
        .with_state(state)
        .layer(axum::Extension(auth));
        let check = |app: axum::Router| async move {
            app.oneshot(request(Method::GET, "/v1/me", 1001, ""))
                .await
                .unwrap()
                .status()
        };
        assert_eq!(check(app.clone()).await, StatusCode::UNAUTHORIZED);
        std::fs::write(
            &path,
            "[[nodes]]\nnode_key = 'nodekey:one'\nuser_id = 1\nmember_id = 'alice'\n",
        )
        .unwrap();
        assert_eq!(check(app.clone()).await, StatusCode::OK);
        std::fs::write(&path, "nodes = []\n").unwrap();
        assert_eq!(check(app.clone()).await, StatusCode::UNAUTHORIZED);
        std::fs::write(&path, "not valid toml [").unwrap();
        assert_eq!(check(app.clone()).await, StatusCode::UNAUTHORIZED);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(check(app).await, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn tls_certificate_lookup_uses_durable_enrollment_and_observes_revocation() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let pin = crate::room_tls::CertificatePin::parse(&"ab".repeat(32)).unwrap();
        state
            .rooms
            .lock()
            .unwrap()
            .authority_enroll(*pin.as_bytes(), "nodekey:cert", 7, "charlie")
            .unwrap();
        let auth = RoomAuth::new(Arc::new(Fake), vec![], state.rooms.clone());
        let app = crate::app_router(
            crate::BrowserOrigins::default(),
            crate::AllowedHosts::default(),
        )
        .with_state(state.clone())
        .layer(axum::Extension(auth));
        let tls_request = || {
            let mut req = request(Method::GET, "/v1/me", 1001, "");
            req.extensions_mut()
                .insert(ConnectInfo(crate::room_tls::RoomConnectionInfo {
                    remote: SocketAddr::from(([127, 0, 0, 1], 1001)),
                    certificate: Some(pin.clone()),
                    closer: None,
                }));
            req
        };
        let response = app.clone().oneshot(tls_request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["participant_id"],
            "charlie"
        );
        state
            .rooms
            .lock()
            .unwrap()
            .authority_revoke(pin.as_bytes())
            .unwrap();
        assert_eq!(
            app.oneshot(tls_request()).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn scoped_local_session_rejects_ambient_and_forged_requests() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        state
            .rooms
            .lock()
            .unwrap()
            .authority_enroll([1; 32], "nodekey:one", 1, "alice")
            .unwrap();
        let mut auth = RoomAuth::new(
            Arc::new(Fake),
            vec![Enrollment {
                node_key: "nodekey:one".into(),
                user_id: 1,
                member_id: "alice".into(),
            }],
            state.rooms.clone(),
        );
        auth.require_local_session = true;
        auth.local_session_secret = Some(Arc::from("local-session-secret"));
        let app = crate::app_router(
            crate::BrowserOrigins::default(),
            crate::AllowedHosts::default(),
        )
        .with_state(state.clone())
        .layer(axum::Extension(auth));
        async fn send(
            app: axum::Router,
            header: Option<&str>,
            ambient: Option<(&str, &str)>,
        ) -> StatusCode {
            let mut req = request(Method::GET, "/v1/me", 1001, "");
            if let Some(value) = header {
                req.headers_mut()
                    .insert("x-ocean-room-session", value.parse().unwrap());
            }
            if let Some((name, value)) = ambient {
                req.headers_mut().insert(
                    axum::http::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    value.parse().unwrap(),
                );
            }
            app.oneshot(req).await.unwrap().status()
        }
        assert_eq!(
            send(app.clone(), None, None).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(app.clone(), Some("wrong"), None).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(
                app.clone(),
                Some("local-session-secret"),
                Some(("cookie", "browser=1"))
            )
            .await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(
                app.clone(),
                Some("local-session-secret"),
                Some(("origin", "https://example.org"))
            )
            .await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(app.clone(), Some("local-session-secret"), None).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        let mut create = request(
            Method::POST,
            "/v1/rooms/persistent",
            1001,
            r#"{"key":"blocked","name":"Blocked"}"#,
        );
        create.headers_mut().insert(
            "x-ocean-room-session",
            "local-session-secret".parse().unwrap(),
        );
        assert_eq!(
            app.clone().oneshot(create).await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(state
            .rooms
            .lock()
            .unwrap()
            .get(&RoomKey::new("blocked"))
            .unwrap()
            .is_none());
        state
            .rooms
            .lock()
            .unwrap()
            .authority_begin_revoke(&[1; 32])
            .unwrap();
        assert_eq!(
            send(app, Some("local-session-secret"), None).await,
            StatusCode::UNAUTHORIZED
        );
    }

    struct FixedPeer;
    #[async_trait]
    impl PeerProvider for FixedPeer {
        fn verifies_connection_binding(&self) -> bool {
            true
        }
        async fn identify(&self, _remote: SocketAddr) -> anyhow::Result<ObservedPeer> {
            Ok(ObservedPeer {
                node_key: "nodekey:one".into(),
                user_id: 1,
            })
        }
    }

    struct CurrentAddressOnly;
    #[async_trait]
    impl PeerProvider for CurrentAddressOnly {
        async fn identify(&self, _: SocketAddr) -> anyhow::Result<ObservedPeer> {
            Ok(ObservedPeer {
                node_key: "nodekey:one".into(),
                user_id: 1,
            })
        }
    }

    #[tokio::test]
    async fn remote_access_denies_address_only_identity() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let auth = RoomAuth::new(
            Arc::new(CurrentAddressOnly),
            vec![Enrollment {
                node_key: "nodekey:one".into(),
                user_id: 1,
                member_id: "alice".into(),
            }],
            state.rooms.clone(),
        );
        let app = crate::app_router(
            crate::BrowserOrigins::default(),
            crate::AllowedHosts::default(),
        )
        .with_state(state)
        .layer(axum::Extension(auth));
        let request = Request::builder()
            .method(Method::GET)
            .uri("/v1/me")
            .header("host", "localhost")
            .extension(ConnectInfo(SocketAddr::from(([100, 100, 100, 1], 1234))))
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.oneshot(request).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn tcp_router_gets_real_connection_info() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let auth = RoomAuth::new(
            Arc::new(FixedPeer),
            vec![Enrollment {
                node_key: "nodekey:one".into(),
                user_id: 1,
                member_id: "alice".into(),
            }],
            state.rooms.clone(),
        );
        let app = crate::app_router(
            crate::BrowserOrigins::default(),
            crate::AllowedHosts::default(),
        )
        .with_state(state)
        .layer(axum::Extension(auth));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let response = reqwest::get(format!("http://{addr}/v1/me")).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap()["participant_id"],
            "alice"
        );
        server.abort();
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn localapi_whois_uses_observed_tcp_address_and_user() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let temp = tempfile::tempdir().unwrap();
        let socket = temp.path().join("tailscaled.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let server = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut buffer = vec![0; 4096];
            let size = conn.read(&mut buffer).await.unwrap();
            let request = String::from_utf8(buffer[..size].to_vec()).unwrap();
            assert!(request.starts_with("GET /localapi/v0/whois?"));
            assert!(request.contains("addr=100.64.0.2%3A4321"), "{request}");
            assert!(request.contains("proto=tcp"), "{request}");
            let body = r#"{"Node":{"Key":"nodekey:abc","User":42},"UserProfile":{"ID":42}}"#;
            let reply = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
            conn.write_all(reply.as_bytes()).await.unwrap();
        });
        let peer = TailscaleLocalApi::new(socket)
            .identify("100.64.0.2:4321".parse().unwrap())
            .await
            .unwrap();
        assert_eq!(peer.node_key, "nodekey:abc");
        assert_eq!(peer.user_id, 42);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn legacy_local_cannot_read_or_mutate_ordering_rooms() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let room = RoomKey::new("ordering");
        {
            let mut store = state.rooms.lock().unwrap();
            store
                .create(room.clone(), "Shared", None, chrono::Utc::now())
                .unwrap();
            store
                .add_participant(
                    &room,
                    ocean_core::RoomParticipant {
                        id: "alice".into(),
                        kind: RoomParticipantKind::Human,
                        display_name: "Alice".into(),
                    },
                    chrono::Utc::now(),
                )
                .unwrap();
            store
                .configure_room_replication(&room, "nodekey:one", true)
                .unwrap();
        }
        let before = state.rooms.lock().unwrap().transcript(&room, None).unwrap();
        let auth = RoomAuth::new(
            Arc::new(Fake),
            vec![Enrollment {
                node_key: "nodekey:one".into(),
                user_id: 1,
                member_id: "alice".into(),
            }],
            state.rooms.clone(),
        );
        let app = crate::app_router(
            crate::BrowserOrigins::default(),
            crate::AllowedHosts::default(),
        )
        .with_state(state.clone())
        .layer(axum::Extension(auth));
        for (method, path, body) in [
            (Method::GET, "/v1/rooms/persistent", ""),
            (Method::GET, "/v1/rooms/persistent/ordering", ""),
            (
                Method::POST,
                "/v1/rooms/persistent/ordering/messages",
                r#"{"body":"must not write"}"#,
            ),
        ] {
            assert_eq!(
                app.clone()
                    .oneshot(request(method, path, 1001, body))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN,
                "{path}"
            );
        }
        assert_eq!(
            state.rooms.lock().unwrap().transcript(&room, None).unwrap(),
            before
        );
    }

    #[tokio::test]
    async fn configured_replica_is_excluded_from_all_room_routes_and_lists() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let room = RoomKey::new("replica");
        let roster = [ocean_core::RoomParticipant {
            id: "alice".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Alice".into(),
        }];
        state
            .rooms
            .lock()
            .unwrap()
            .provision_room_replica(
                &room,
                "Shared",
                "nodekey:owner",
                &roster,
                chrono::Utc::now(),
            )
            .unwrap();
        let auth = RoomAuth::new(
            Arc::new(Fake),
            vec![Enrollment {
                node_key: "nodekey:one".into(),
                user_id: 1,
                member_id: "alice".into(),
            }],
            state.rooms.clone(),
        );
        let app = crate::app_router(
            crate::BrowserOrigins::default(),
            crate::AllowedHosts::default(),
        )
        .layer(axum::Extension(auth))
        .with_state(state.clone());
        for (method, path, body) in [
            (Method::GET, "/v1/rooms/persistent/replica", ""),
            (Method::GET, "/v1/rooms/persistent/replica/board", ""),
            (Method::GET, "/v1/rooms/persistent", ""),
            (
                Method::POST,
                "/v1/rooms/persistent/replica/messages",
                r#"{"author_id":"alice","body":"work"}"#,
            ),
        ] {
            let response = app
                .clone()
                .oneshot(request(method, path, 1001, body))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
        }
        assert!(state
            .rooms
            .lock()
            .unwrap()
            .transcript(&room, None)
            .unwrap()
            .is_empty());
    }
}

#[cfg(all(test, unix))]
mod direct_tls_admission_tests {
    use super::*;
    use ocean_core::{RoomMessageKind, RoomParticipant, RoomParticipantKind};
    use ocean_store::RoomStore;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn request(
        tls: &crate::room_tls::RoomTls,
        pin: &crate::room_tls::CertificatePin,
        address: SocketAddr,
        method: &str,
        path: &str,
        body: &str,
    ) -> String {
        controlled_request(tls, pin, address, method, path, body, Some("remote")).await
    }

    async fn controlled_request(
        tls: &crate::room_tls::RoomTls,
        pin: &crate::room_tls::CertificatePin,
        address: SocketAddr,
        method: &str,
        path: &str,
        body: &str,
        mode: Option<&str>,
    ) -> String {
        let mut client = tls
            .connect(
                tokio::net::TcpStream::connect(address).await.unwrap(),
                "ocean-room.test".into(),
                pin,
            )
            .await
            .unwrap();
        let fixture = mode
            .map(|value| format!("X-Test-Source: {value}\r\n"))
            .unwrap_or_default();
        client.write_all(format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\n{fixture}Content-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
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

    async fn inject_test_peer(mut request: Request, next: Next) -> Response {
        if let Some(mode) = request
            .headers()
            .get("x-test-source")
            .and_then(|value| value.to_str().ok())
        {
            let ip = if mode == "local" {
                "100.64.0.2:1234"
            } else {
                "100.64.0.3:1234"
            };
            let self_node = if mode == "self" {
                "nodekey:alice"
            } else {
                "nodekey:local"
            };
            request
                .extensions_mut()
                .insert(ConnectInfo(ip.parse::<SocketAddr>().unwrap()));
            request
                .extensions_mut()
                .insert(crate::TestRoomListenerSelfNode(self_node.into()));
        }
        next.run(request).await
    }

    #[tokio::test]
    async fn actual_tls_listener_admits_only_fenced_ordering_routes() {
        let (_dir, alice, server_tls, alice_pin, server_pin) = crate::room_tls::tests::fixture();
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        let room = RoomKey::new("shared");
        let person = RoomParticipant {
            id: "alice".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Alice".into(),
        };
        let configure = |store: &mut ocean_store::SqliteRoomStore| {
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
                .add_participant(&room, person.clone(), chrono::Utc::now())
                .unwrap();
            store
                .configure_room_replication(&room, "nodekey:owner", true)
                .unwrap();
            store
                .authority_enroll(*alice_pin.as_bytes(), "nodekey:alice", 1, "alice")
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
            let quarantined = RoomKey::new("quarantined");
            store
                .create(quarantined.clone(), "Quarantined", None, chrono::Utc::now())
                .unwrap();
            store
                .add_participant(&quarantined, person.clone(), chrono::Utc::now())
                .unwrap();
            store
                .configure_room_replication(&quarantined, "nodekey:owner", true)
                .unwrap();
            store
                .provision_room_replica(
                    &RoomKey::new("replica"),
                    "Replica",
                    "nodekey:owner",
                    &[person.clone()],
                    chrono::Utc::now(),
                )
                .unwrap();
        };
        configure(&mut state.rooms.lock().unwrap());
        let auth = RoomAuth::new(
            Arc::new(TailscaleLocalApi::from_config()),
            vec![],
            state.rooms.clone(),
        );
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = tcp.local_addr().unwrap();
        let listener = crate::room_tls::RoomTlsListener::new(tcp, server_tls.clone());
        let app = crate::room_only_router(
            crate::BrowserOrigins::default(),
            crate::AllowedHosts::default(),
        )
        .with_state(state.clone())
        .layer(axum::Extension(auth))
        .layer(axum::Extension(crate::RoomListenerSources(vec![
            "100.64.0.2".parse().unwrap(),
        ])))
        .layer(axum::middleware::from_fn(inject_test_peer))
        .layer(axum::middleware::from_fn(
            crate::room_tls::attach_socket_info,
        ));
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<crate::room_tls::RoomConnectionInfo>(),
            )
            .await
            .unwrap();
        });
        let probe = format!(
            "/v1/rooms/persistent/shared/replication/receipts/{}",
            "99".repeat(32)
        );
        for mode in [None, Some("local")] {
            assert!(
                controlled_request(&alice, &server_pin, address, "GET", &probe, "", mode)
                    .await
                    .starts_with("HTTP/1.1 401"),
                "source fixture {mode:?}"
            );
        }
        assert!(request(&alice, &server_pin, address, "GET", &probe, "")
            .await
            .starts_with("HTTP/1.1 403"));
        let mut exclusive = ocean_store::SqliteRoomStore::open_multiplayer_exclusive(
            temp.path().join("rooms-exclusive.db"),
        )
        .unwrap();
        configure(&mut exclusive);
        rusqlite::Connection::open(temp.path().join("rooms-exclusive.db"))
            .unwrap()
            .execute(
                "INSERT INTO room_ordering_legacy_quarantine(room_id) VALUES('quarantined')",
                [],
            )
            .unwrap();
        *state.rooms.lock().unwrap() = exclusive;
        assert!(controlled_request(
            &alice,
            &server_pin,
            address,
            "GET",
            &probe,
            "",
            Some("self")
        )
        .await
        .starts_with("HTTP/1.1 401"));
        assert!(request(&alice, &server_pin, address, "GET", &probe, "")
            .await
            .starts_with("HTTP/1.1 404"));
        for path in [
            "/v1/rooms/persistent/shared",
            "/v1/rooms/persistent/shared/transcript",
            "/v1/rooms/persistent/shared/replication/transcript",
        ] {
            let response = request(&alice, &server_pin, address, "GET", path, "").await;
            assert!(response.starts_with("HTTP/1.1 200"), "{path}: {response}");
            for secret in [
                "PRIVATE_WORKSPACE",
                "PRIVATE_AUDIT",
                "PRIVATE_DECISION",
                "PRIVATE_SESSION",
            ] {
                assert!(!response.contains(secret), "private data in {path}");
            }
            assert!(
                response.contains("[room agent authority audit]")
                    && response.contains("\"has_more\":true")
            );
            let cursor: u64 = response
                .split("\"next_seq\":")
                .nth(1)
                .unwrap()
                .chars()
                .take_while(|ch| ch.is_ascii_digit())
                .collect::<String>()
                .parse()
                .unwrap();
            let continuation = request(
                &alice,
                &server_pin,
                address,
                "GET",
                &format!("/v1/rooms/persistent/shared/transcript?after_seq={cursor}&limit=1"),
                "",
            )
            .await;
            assert!(
                continuation.starts_with("HTTP/1.1 200")
                    && continuation.contains("\"has_more\":true")
            );
            assert!(continuation.contains(&format!("\"seq\":{}", cursor + 1)));
        }
        for (method, path) in [
            ("GET", "/v1/me"),
            ("GET", "/v1/rooms/persistent/quarantined"),
            ("POST", "/v1/rooms/persistent/shared/messages"),
            ("GET", "/v1/rooms/persistent/replica/replication/transcript"),
            ("GET", "/v1/rooms/persistent/shared/replication/submit"),
        ] {
            let response = request(&alice, &server_pin, address, method, path, "{}").await;
            assert!(
                response.starts_with("HTTP/1.1 403") || response.starts_with("HTTP/1.1 405"),
                "{method} {path}: {response}"
            );
        }
        assert!(
            request(&server_tls, &server_pin, address, "GET", &probe, "")
                .await
                .starts_with("HTTP/1.1 401")
        );
        let event = "ab".repeat(32);
        let body = serde_json::json!({"event_id":event,"body":"hello","expected_member":"alice","expected_user_id":1}).to_string();
        let response = request(
            &alice,
            &server_pin,
            address,
            "POST",
            "/v1/rooms/persistent/shared/replication/submit",
            &body,
        )
        .await;
        assert!(
            response.starts_with("HTTP/1.1 200") && response.contains("hello"),
            "{response}"
        );
        let response = request(
            &alice,
            &server_pin,
            address,
            "GET",
            &format!("/v1/rooms/persistent/shared/replication/receipts/{event}"),
            "",
        )
        .await;
        assert!(
            response.starts_with("HTTP/1.1 200") && response.contains("accepted"),
            "{response}"
        );
        let cancel = serde_json::json!({"event_id":"cd".repeat(32),"body":"cancel","expected_member":"alice","expected_user_id":1}).to_string();
        let response = request(
            &alice,
            &server_pin,
            address,
            "POST",
            "/v1/rooms/persistent/shared/replication/cancel",
            &cancel,
        )
        .await;
        assert!(
            response.starts_with("HTTP/1.1 200") && response.contains("cancelled_by_submitter"),
            "{response}"
        );
        let work = serde_json::json!({"event_id":"ef".repeat(32),"job_id":"job1","body":"work","repo":"owner/repo","harness":"ocean","expected_member":"alice","expected_user_id":1}).to_string();
        let response = request(
            &alice,
            &server_pin,
            address,
            "POST",
            "/v1/rooms/persistent/shared/work",
            &work,
        )
        .await;
        assert!(
            response.starts_with("HTTP/1.1 200") && response.contains("policy_denied"),
            "{response}"
        );
        let mut stream = alice
            .connect(
                tokio::net::TcpStream::connect(address).await.unwrap(),
                "ocean-room.test".into(),
                &server_pin,
            )
            .await
            .unwrap();
        stream.write_all(b"GET /v1/rooms/persistent/shared/events HTTP/1.1\r\nHost: localhost\r\nX-Test-Source: remote\r\n\r\n").await.unwrap();
        let mut output = Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            let mut buf = [0; 4096];
            while !String::from_utf8_lossy(&output).contains("[room agent authority audit]") {
                let n = stream.read(&mut buf).await.unwrap();
                assert!(n > 0);
                output.extend_from_slice(&buf[..n]);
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
        state
            .room_authority_fence
            .revoke(*alice_pin.as_bytes(), || {
                state
                    .rooms
                    .lock()
                    .unwrap()
                    .authority_revoke(alice_pin.as_bytes())
                    .map_err(anyhow::Error::from)
            })
            .await
            .unwrap();
        assert!(state
            .rooms
            .lock()
            .unwrap()
            .authority_enroll(*alice_pin.as_bytes(), "nodekey:alice", 1, "alice")
            .is_err());
        assert!(request(&alice, &server_pin, address, "GET", &probe, "")
            .await
            .starts_with("HTTP/1.1 401"));
        server.abort();
    }
}
