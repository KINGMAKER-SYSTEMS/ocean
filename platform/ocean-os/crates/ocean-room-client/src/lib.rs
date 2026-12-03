//! Typed direct Room requests over a fresh, pinned mTLS connection.
//! This client never follows redirects or proxies requests. The server remains
//! the authority for membership, revocation, ordering and job execution.
use anyhow::{ensure, Context};
use http_body_util::{BodyExt, Full};
use hyper::{body::Bytes, header, Method};
use rustls::{
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName},
    RootCertStore,
};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::net::TcpStream;
use zeroize::Zeroizing;

const MAX_PEM: u64 = 64 * 1024;
const MAX_BODY: usize = 4 * 1024 * 1024;
const MAX_FRAME: usize = 1024 * 1024;

trait DirectIo: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin> DirectIo for T {}

struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Clone, Debug)]
pub enum Target {
    Tailnet(SocketAddr),
    Unix(PathBuf),
}

#[derive(Clone)]
pub struct Config {
    pub target: Target,
    pub server_name: String,
    pub ca: PathBuf,
    pub cert: PathBuf,
    pub key: PathBuf,
    pub server_pin: String,
    /// Optional preselected client certificate DER SHA-256. Native clients use
    /// this to prevent a same-path certificate replacement changing identity.
    pub client_pin: Option<[u8; 32]>,
}

#[derive(Clone)]
pub enum Operation {
    Open {
        room: String,
    },
    Transcript {
        room: String,
        after_seq: Option<u64>,
    },
    Events {
        room: String,
        after_seq: Option<u64>,
    },
    Receipt {
        room: String,
        event_id: String,
    },
    Submit {
        room: String,
        event_id: String,
        member: String,
        user_id: u64,
        body: String,
    },
    Cancel {
        room: String,
        event_id: String,
        member: String,
        user_id: u64,
        body: String,
    },
    Work {
        room: String,
        event_id: String,
        job_id: String,
        repo: String,
        harness: String,
        member: String,
        user_id: u64,
        body: String,
    },
}

pub fn valid_address(address: SocketAddr) -> bool {
    address.port() != 0
        && match address.ip() {
            IpAddr::V4(ip) => {
                let o = ip.octets();
                o[0] == 100 && (64..=127).contains(&o[1])
            }
            IpAddr::V6(ip) => {
                let s = ip.segments();
                s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
            }
        }
}
pub fn valid_event_id(event: &str) -> bool {
    event.len() == 64
        && event
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn pin_bytes(raw: &str) -> anyhow::Result<[u8; 32]> {
    ensure!(
        raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid certificate pin"
    );
    let mut pin = [0u8; 32];
    for (index, pair) in raw.as_bytes().chunks_exact(2).enumerate() {
        let nibble = |b: u8| {
            if b.is_ascii_digit() {
                b - b'0'
            } else {
                b.to_ascii_lowercase() - b'a' + 10
            }
        };
        pin[index] = nibble(pair[0]) * 16 + nibble(pair[1]);
    }
    Ok(pin)
}
fn read_pem(path: &Path, private: bool) -> anyhow::Result<Zeroizing<Vec<u8>>> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    #[cfg(not(unix))]
    if private {
        anyhow::bail!("room TLS private key custody is unsupported on this platform");
    }
    let file = options.open(path).context("open room TLS material")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_PEM,
        "invalid room TLS file"
    );
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::MetadataExt;
        ensure!(metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o077 == 0 && metadata.nlink() == 1,
            "room TLS private key must be owned by this user with no group/other access and one link");
    }
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(MAX_PEM + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_PEM, "room TLS file too large");
    Ok(bytes)
}
fn tls_config(config: &Config) -> anyhow::Result<Arc<rustls::ClientConfig>> {
    let ca = read_pem(&config.ca, false)?;
    let cert = read_pem(&config.cert, false)?;
    let key = read_pem(&config.key, true)?;
    let mut roots = RootCertStore::empty();
    let cas = CertificateDer::pem_slice_iter(&ca).collect::<Result<Vec<_>, _>>()?;
    ensure!(!cas.is_empty(), "empty room TLS CA");
    for ca in cas {
        roots.add(ca)?;
    }
    let certs = CertificateDer::pem_slice_iter(&cert).collect::<Result<Vec<_>, _>>()?;
    ensure!(!certs.is_empty(), "empty client certificate chain");
    if let Some(expected) = config.client_pin {
        ensure!(
            Sha256::digest(certs[0].as_ref()).as_slice() == expected,
            "client certificate changed"
        );
    }
    let key = PrivateKeyDer::from_pem_slice(&key)?;
    let mut client = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_client_auth_cert(certs, key)?;
    client.resumption = rustls::client::Resumption::disabled();
    Ok(Arc::new(client))
}

fn prepare(
    operation: Operation,
) -> anyhow::Result<(Method, Vec<u8>, bool, Option<u64>, String, Vec<String>)> {
    let value = match operation {
        Operation::Open { room } => (Method::GET, Vec::new(), false, None, room, Vec::new()),
        Operation::Transcript { room, after_seq } => (
            Method::GET,
            Vec::new(),
            false,
            after_seq,
            room,
            vec!["transcript".into()],
        ),
        Operation::Events { room, after_seq } => (
            Method::GET,
            Vec::new(),
            true,
            after_seq,
            room,
            vec!["events".into()],
        ),
        Operation::Receipt { room, event_id } => {
            ensure!(valid_event_id(&event_id), "invalid event ID");
            (
                Method::GET,
                Vec::new(),
                false,
                None,
                room,
                vec!["replication".into(), "receipts".into(), event_id],
            )
        }
        Operation::Submit {
            room,
            event_id,
            member,
            user_id,
            body,
        } => {
            ensure!(
                valid_event_id(&event_id)
                    && !member.trim().is_empty()
                    && user_id != 0
                    && !body.is_empty()
                    && body.len() <= MAX_BODY,
                "invalid message submission"
            );
            let bytes = serde_json::to_vec(
                &serde_json::json!({"event_id":event_id,"body":body,"expected_member":member,"expected_user_id":user_id}),
            )?;
            (
                Method::POST,
                bytes,
                false,
                None,
                room,
                vec!["replication".into(), "submit".into()],
            )
        }
        Operation::Cancel {
            room,
            event_id,
            member,
            user_id,
            body,
        } => {
            ensure!(
                valid_event_id(&event_id)
                    && !member.trim().is_empty()
                    && user_id != 0
                    && !body.is_empty()
                    && body.len() <= MAX_BODY,
                "invalid message cancellation"
            );
            let bytes = serde_json::to_vec(
                &serde_json::json!({"event_id":event_id,"body":body,"expected_member":member,"expected_user_id":user_id}),
            )?;
            (
                Method::POST,
                bytes,
                false,
                None,
                room,
                vec!["replication".into(), "cancel".into()],
            )
        }
        Operation::Work {
            room,
            event_id,
            job_id,
            repo,
            harness,
            member,
            user_id,
            body,
        } => {
            ensure!(
                valid_event_id(&event_id)
                    && !job_id.trim().is_empty()
                    && !member.trim().is_empty()
                    && user_id != 0
                    && !body.is_empty()
                    && body.len() <= MAX_BODY,
                "invalid work submission"
            );
            let bytes = serde_json::to_vec(
                &serde_json::json!({"event_id":event_id,"job_id":job_id,"body":body,"repo":repo,"harness":harness,"expected_member":member,"expected_user_id":user_id}),
            )?;
            (Method::POST, bytes, false, None, room, vec!["work".into()])
        }
    };
    ensure!(value.1.len() <= MAX_BODY, "encoded request exceeds limit");
    ensure!(
        !value.4.is_empty() && value.4.trim() == value.4,
        "invalid room key"
    );
    Ok(value)
}

/// Owns the HTTP driver until the response is dropped. Callers must consume
/// frames themselves; dropping it closes the exact mTLS connection.
pub struct Response {
    body: hyper::body::Incoming,
    _driver: AbortOnDrop,
    streaming: bool,
    total: usize,
}
impl Response {
    pub async fn next_chunk(&mut self) -> anyhow::Result<Option<Bytes>> {
        loop {
            let frame = if self.streaming {
                self.body.frame().await
            } else {
                tokio::time::timeout(Duration::from_secs(10), self.body.frame())
                    .await
                    .context("ordering response timed out; submission outcome may be uncertain")?
            };
            let Some(frame) = frame else { return Ok(None) };
            let frame =
                frame.context("ordering response ended; submission outcome may be uncertain")?;
            let Ok(bytes) = frame.into_data() else {
                continue;
            };
            self.total = self
                .total
                .checked_add(bytes.len())
                .context("response size overflow")?;
            ensure!(
                (!self.streaming || bytes.len() <= MAX_FRAME)
                    && (self.streaming || self.total <= MAX_BODY),
                "ordering response exceeds limit"
            );
            return Ok(Some(bytes));
        }
    }
}

/// Execute one request with no redirects, proxy, connection pool or retry.
pub async fn send(config: &Config, operation: Operation) -> anyhow::Result<Response> {
    send_inner(config, operation, false).await
}

/// Isolated loopback fixture only. Production clients must use `send`.
#[cfg(feature = "fixture-loopback")]
#[doc(hidden)]
pub async fn send_fixture(config: &Config, operation: Operation) -> anyhow::Result<Response> {
    send_inner(config, operation, true).await
}

async fn send_inner(
    config: &Config,
    operation: Operation,
    allow_test_loopback: bool,
) -> anyhow::Result<Response> {
    if let Target::Tailnet(address) = config.target {
        ensure!(
            valid_address(address)
                || (cfg!(any(test, feature = "fixture-loopback"))
                    && allow_test_loopback
                    && address.ip().is_loopback()
                    && address.port() != 0),
            "ordering address must be a literal Tailscale IP and nonzero port"
        );
    }
    let pin = pin_bytes(&config.server_pin)?;
    let tls = tls_config(config)?;
    let host = match &config.target {
        Target::Tailnet(address) => address.to_string(),
        Target::Unix(_) => "localhost".into(),
    };
    let mut url = reqwest::Url::parse(&format!("http://{host}/"))?;
    let (method, body, streaming, after_seq, room, suffix) = prepare(operation)?;
    {
        let mut path = url
            .path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid ordering address"))?;
        path.extend(["v1", "rooms", "persistent", &room]);
        path.extend(suffix.iter().map(String::as_str));
    }
    if let Some(seq) = after_seq {
        url.query_pairs_mut()
            .append_pair("after_seq", &seq.to_string());
    }
    let path = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    let name = ServerName::try_from(config.server_name.clone())
        .context("invalid ordering TLS server name")?;
    tokio::time::timeout(Duration::from_secs(10), async {
        let socket: Box<dyn DirectIo> = match &config.target {
            Target::Tailnet(address) => {
                let socket = TcpStream::connect(address).await?;
                ensure!(socket.peer_addr()? == *address, "ordering address changed");
                Box::new(socket)
            }
            Target::Unix(path) => {
                #[cfg(unix)]
                {
                    let socket = tokio::net::UnixStream::connect(path).await?;
                    ensure!(
                        socket.peer_cred()?.uid() == unsafe { libc::geteuid() },
                        "local room socket peer changed"
                    );
                    Box::new(socket)
                }
                #[cfg(not(unix))]
                {
                    let _ = path;
                    anyhow::bail!("local room sockets are unsupported on this platform")
                }
            }
        };
        let stream = tokio_rustls::TlsConnector::from(tls)
            .connect(name, socket)
            .await?;
        let cert = stream
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|chain| chain.first())
            .context("missing ordering certificate")?;
        ensure!(
            Sha256::digest(cert.as_ref()).as_slice() == pin,
            "ordering certificate pin mismatch"
        );
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream)).await?;
        let driver = AbortOnDrop(tokio::spawn(async move {
            let _ = connection.await;
        }));
        let request = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, host)
            .header(header::CONNECTION, "close")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(body)))?;
        let response = sender
            .send_request(request)
            .await
            .context("ordering request failed; submission outcome may be uncertain")?;
        ensure!(
            response.status().is_success(),
            "ordering returned HTTP {}",
            response.status()
        );
        let expected = if streaming {
            "text/event-stream"
        } else {
            "application/json"
        };
        ensure!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.split(';').next() == Some(expected)),
            "invalid ordering response type"
        );
        Ok(Response {
            body: response.into_body(),
            _driver: driver,
            streaming,
            total: 0,
        })
    })
    .await
    .context("ordering connection timed out; submission outcome may be uncertain")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_identity_and_distinct_cancellation_path_are_preserved() {
        let id = "ab".repeat(32);
        let request = |cancel| {
            if cancel {
                Operation::Cancel {
                    room: "shared".into(),
                    event_id: id.clone(),
                    member: "alice".into(),
                    user_id: 7,
                    body: "exact body".into(),
                }
            } else {
                Operation::Submit {
                    room: "shared".into(),
                    event_id: id.clone(),
                    member: "alice".into(),
                    user_id: 7,
                    body: "exact body".into(),
                }
            }
        };
        let (_, submitted, _, _, _, submit_path) = prepare(request(false)).unwrap();
        let (_, cancelled, _, _, _, cancel_path) = prepare(request(true)).unwrap();
        assert_eq!(submit_path, ["replication", "submit"]);
        assert_eq!(cancel_path, ["replication", "cancel"]);
        assert_eq!(submitted, cancelled);
        let body: serde_json::Value = serde_json::from_slice(&cancelled).unwrap();
        assert_eq!(body["event_id"], id);
        assert_eq!(body["body"], "exact body");
        assert!(prepare(Operation::Receipt {
            room: "shared".into(),
            event_id: "bad".into()
        })
        .is_err());
        assert!(valid_address("100.108.56.88:8444".parse().unwrap()));
        assert!(!valid_address("127.0.0.1:8444".parse().unwrap()));
        assert!(pin_bytes("bad").is_err());
    }

    #[test]
    fn encoded_body_limit_counts_json_escaping() {
        assert!(prepare(Operation::Submit {
            room: "shared".into(),
            event_id: "ab".repeat(32),
            member: "alice".into(),
            user_id: 7,
            body: "\\".repeat(MAX_BODY / 2),
        })
        .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn private_key_custody_rejects_links_and_broad_permissions() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("node.key");
        std::fs::write(&key, b"private").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_pem(&key, true).is_err());
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(read_pem(&key, true).is_ok());
        let link = dir.path().join("symlink.key");
        symlink(&key, &link).unwrap();
        assert!(read_pem(&link, true).is_err());
        std::fs::hard_link(&key, dir.path().join("hard.key")).unwrap();
        assert!(read_pem(&key, true).is_err());
    }
}
