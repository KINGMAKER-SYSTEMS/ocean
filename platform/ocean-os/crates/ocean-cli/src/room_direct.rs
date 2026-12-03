//! Direct, pinned mTLS access to an ordering daemon. No proxy or redirect can
//! carry the original peer certificate; the socket itself is the identity.
use anyhow::{ensure, Context};
use clap::{Args, Subcommand};
use http_body_util::{BodyExt, Full};
use hyper::{body::Bytes, header, Method};
use rustls::{
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName},
    RootCertStore,
};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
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

#[derive(Debug, Args)]
pub(crate) struct DirectRoom {
    /// Literal Tailscale IP and port of the ordering daemon.
    #[arg(long, conflicts_with = "socket", required_unless_present = "socket")]
    address: Option<SocketAddr>,
    /// Direct owner-only Unix socket on the ordering host (still uses mTLS).
    #[arg(long, conflicts_with = "address", required_unless_present = "address")]
    socket: Option<PathBuf>,
    /// DNS name in the ordering certificate; no DNS lookup is performed.
    #[arg(long)]
    server_name: String,
    #[arg(long)]
    ca: PathBuf,
    #[arg(long)]
    cert: PathBuf,
    #[arg(long)]
    key: PathBuf,
    /// SHA-256 of the exact ordering certificate DER, in hexadecimal.
    #[arg(long)]
    server_pin: String,
    #[command(subcommand)]
    operation: Operation,
}

#[derive(Debug, Subcommand)]
enum Operation {
    /// Open the ordering room projection.
    Open {
        room: String,
    },
    Transcript {
        room: String,
        #[arg(long)]
        after_seq: Option<u64>,
    },
    Events {
        room: String,
        #[arg(long)]
        after_seq: Option<u64>,
    },
    Receipt {
        room: String,
        event_id: String,
    },
    /// Read the message body from stdin; an exact event ID is required.
    Submit {
        room: String,
        event_id: String,
        #[arg(long)]
        member: String,
        #[arg(long)]
        user_id: u64,
    },
    /// Explicitly cancel an uncertain message using its exact original body.
    Cancel {
        room: String,
        event_id: String,
        #[arg(long)]
        member: String,
        #[arg(long)]
        user_id: u64,
    },
    /// Read the work description from stdin. A lost response is uncertain and
    /// must not be automatically retried.
    Work {
        room: String,
        event_id: String,
        job_id: String,
        #[arg(long)]
        repo: String,
        #[arg(long)]
        harness: String,
        #[arg(long)]
        member: String,
        #[arg(long)]
        user_id: u64,
    },
}

fn valid_address(address: SocketAddr) -> bool {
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

fn tls_config(ca: &Path, cert: &Path, key: &Path) -> anyhow::Result<Arc<rustls::ClientConfig>> {
    let ca = read_pem(ca, false)?;
    let cert = read_pem(cert, false)?;
    let key = read_pem(key, true)?;
    let mut roots = RootCertStore::empty();
    let cas = CertificateDer::pem_slice_iter(&ca).collect::<Result<Vec<_>, _>>()?;
    ensure!(!cas.is_empty(), "empty room TLS CA");
    for ca in cas {
        roots.add(ca)?;
    }
    let certs = CertificateDer::pem_slice_iter(&cert).collect::<Result<Vec<_>, _>>()?;
    ensure!(!certs.is_empty(), "empty client certificate chain");
    let key = PrivateKeyDer::from_pem_slice(&key)?;
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_client_auth_cert(certs, key)?;
    config.resumption = rustls::client::Resumption::disabled();
    Ok(Arc::new(config))
}

fn valid_event_id(event: &str) -> bool {
    event.len() == 64
        && event
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn stdin_body(input: &mut impl Read) -> anyhow::Result<String> {
    let mut body = Vec::new();
    input.take(MAX_BODY as u64 + 1).read_to_end(&mut body)?;
    ensure!(
        !body.is_empty() && body.len() <= MAX_BODY,
        "invalid or oversized stdin body"
    );
    Ok(String::from_utf8(body)?)
}

pub(crate) async fn run(args: DirectRoom) -> anyhow::Result<()> {
    execute(args, false, &mut std::io::stdin(), &mut std::io::stdout()).await
}

async fn execute(
    args: DirectRoom,
    allow_test_loopback: bool,
    input: &mut impl Read,
    output: &mut impl Write,
) -> anyhow::Result<()> {
    ensure!(
        args.address.is_some() != args.socket.is_some(),
        "select one direct ordering transport"
    );
    if let Some(address) = args.address {
        ensure!(
            valid_address(address)
                || (cfg!(test)
                    && allow_test_loopback
                    && address.ip().is_loopback()
                    && address.port() != 0),
            "ordering address must be a literal Tailscale IP and nonzero port"
        );
    }
    let pin = pin_bytes(&args.server_pin)?;
    let config = tls_config(&args.ca, &args.cert, &args.key)?;
    let host = args
        .address
        .map(|address| address.to_string())
        .unwrap_or_else(|| "localhost".to_owned());
    let mut url = reqwest::Url::parse(&format!("http://{host}/"))?;
    let (method, body, stream, after_seq, room, suffix) = match args.operation {
        Operation::Open { room } => (Method::GET, Vec::new(), false, None, room, Vec::new()),
        Operation::Transcript { room, after_seq } => (
            Method::GET,
            Vec::new(),
            false,
            after_seq,
            room,
            vec!["transcript".to_string()],
        ),
        Operation::Events { room, after_seq } => (
            Method::GET,
            Vec::new(),
            true,
            after_seq,
            room,
            vec!["events".to_string()],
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
        } => {
            ensure!(
                valid_event_id(&event_id) && !member.trim().is_empty() && user_id != 0,
                "invalid submission identity"
            );
            let body = serde_json::to_vec(
                &serde_json::json!({"event_id":event_id,"body":stdin_body(input)?,"expected_member":member,"expected_user_id":user_id}),
            )?;
            (
                Method::POST,
                body,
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
        } => {
            ensure!(
                valid_event_id(&event_id) && !member.trim().is_empty() && user_id != 0,
                "invalid cancellation identity"
            );
            let body = serde_json::to_vec(
                &serde_json::json!({"event_id":event_id,"body":stdin_body(input)?,"expected_member":member,"expected_user_id":user_id}),
            )?;
            (
                Method::POST,
                body,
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
        } => {
            ensure!(
                valid_event_id(&event_id)
                    && !job_id.trim().is_empty()
                    && !member.trim().is_empty()
                    && user_id != 0,
                "invalid work identity"
            );
            let body = serde_json::to_vec(
                &serde_json::json!({"event_id":event_id,"job_id":job_id,"body":stdin_body(input)?,"repo":repo,"harness":harness,"expected_member":member,"expected_user_id":user_id}),
            )?;
            (Method::POST, body, false, None, room, vec!["work".into()])
        }
    };
    ensure!(!room.is_empty() && room.trim() == room, "invalid room key");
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
    let name =
        ServerName::try_from(args.server_name).context("invalid ordering TLS server name")?;
    let response = tokio::time::timeout(Duration::from_secs(10), async {
        let socket: Box<dyn DirectIo> = if let Some(address) = args.address {
            let socket = TcpStream::connect(address).await?;
            ensure!(socket.peer_addr()? == address, "ordering address changed");
            Box::new(socket)
        } else {
            #[cfg(unix)]
            {
                let socket = tokio::net::UnixStream::connect(
                    args.socket
                        .as_ref()
                        .context("local room socket unavailable")?,
                )
                .await?;
                ensure!(
                    socket.peer_cred()?.uid() == unsafe { libc::geteuid() },
                    "local room socket peer changed"
                );
                Box::new(socket)
            }
            #[cfg(not(unix))]
            {
                anyhow::bail!("local room sockets are unsupported on this platform")
            }
        };
        let stream = tokio_rustls::TlsConnector::from(config)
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
        // No HTTP bytes leave the process until normal PKI and the exact pin pass.
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream)).await?;
        let driver = AbortOnDrop(tokio::spawn(async move {
            let _ = connection.await;
        }));
        let request = hyper::Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::HOST, host)
            .header(header::CONNECTION, "close")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(body)))?;
        let response = sender
            .send_request(request)
            .await
            .context("ordering request failed; submission outcome may be uncertain")?;
        Ok::<_, anyhow::Error>((response, driver))
    })
    .await
    .context("ordering connection timed out; submission outcome may be uncertain")??;
    let (response, driver) = response;
    let status = response.status();
    ensure!(status.is_success(), "ordering returned HTTP {status}");
    let content_type = if stream {
        "text/event-stream"
    } else {
        "application/json"
    };
    ensure!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.split(';').next() == Some(content_type)),
        "invalid ordering response type"
    );
    let mut body = response.into_body();
    let mut total = 0usize;
    loop {
        let next = if stream {
            body.frame().await
        } else {
            tokio::time::timeout(Duration::from_secs(10), body.frame())
                .await
                .context("ordering response timed out; submission outcome may be uncertain")?
        };
        let Some(frame) = next else { break };
        let frame =
            frame.context("ordering response ended; submission outcome may be uncertain")?;
        let Ok(bytes) = frame.into_data() else {
            continue;
        };
        total = total
            .checked_add(bytes.len())
            .context("response size overflow")?;
        ensure!(
            (!stream || bytes.len() <= MAX_FRAME) && (stream || total <= MAX_BODY),
            "ordering response exceeds limit"
        );
        output.write_all(&bytes)?;
        output.flush()?;
    }
    drop(driver);
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn openssl(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("openssl")
            .current_dir(dir)
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn requires_tailnet_address_and_exact_hex_ids() {
        use clap::Parser;
        assert!(valid_address("100.108.56.88:8444".parse().unwrap()));
        assert!(!valid_address("127.0.0.1:8444".parse().unwrap()));
        assert!(!valid_address("100.108.56.88:0".parse().unwrap()));
        assert!(pin_bytes(&"ab".repeat(32)).is_ok());
        assert!(pin_bytes("ab").is_err());
        assert!(valid_event_id(&"12".repeat(32)));
        assert!(!valid_event_id(&"AB".repeat(32)));
        let cli = crate::Cli::try_parse_from([
            "ocean-rs",
            "room-direct",
            "--address",
            "100.108.56.88:8444",
            "--server-name",
            "ocean-room.test",
            "--ca",
            "ca.pem",
            "--cert",
            "node.pem",
            "--key",
            "node.key",
            "--server-pin",
            &"ab".repeat(32),
            "transcript",
            "shared",
        ])
        .unwrap();
        assert!(matches!(cli.cmd, crate::Cmd::RoomDirect(_)));
    }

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
        let hard_link = dir.path().join("hard.key");
        std::fs::hard_link(&key, &hard_link).unwrap();
        assert!(read_pem(&key, true).is_err());
    }

    #[tokio::test]
    async fn direct_mtls_sends_only_after_exact_server_pin_matches() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        openssl(
            dir.path(),
            &[
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:P-256",
                "-nodes",
                "-keyout",
                "ca.key",
                "-out",
                "ca.pem",
                "-days",
                "1",
                "-subj",
                "/CN=Room Test CA",
                "-addext",
                "basicConstraints=critical,CA:TRUE",
                "-addext",
                "keyUsage=critical,keyCertSign,cRLSign",
            ],
        );
        std::fs::write(dir.path().join("ext.cnf"), "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth,clientAuth\nsubjectAltName=DNS:ocean-room.test\n").unwrap();
        for name in ["alice", "bob"] {
            let key = format!("{name}.key");
            let csr = format!("{name}.csr");
            let cert = format!("{name}.pem");
            let subject = format!("/CN={name}");
            openssl(
                dir.path(),
                &[
                    "req",
                    "-new",
                    "-newkey",
                    "ec",
                    "-pkeyopt",
                    "ec_paramgen_curve:P-256",
                    "-nodes",
                    "-keyout",
                    &key,
                    "-out",
                    &csr,
                    "-subj",
                    &subject,
                ],
            );
            openssl(
                dir.path(),
                &[
                    "x509",
                    "-req",
                    "-in",
                    &csr,
                    "-CA",
                    "ca.pem",
                    "-CAkey",
                    "ca.key",
                    "-CAcreateserial",
                    "-out",
                    &cert,
                    "-days",
                    "1",
                    "-extfile",
                    "ext.cnf",
                ],
            );
            std::fs::set_permissions(dir.path().join(key), std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }
        let ca = std::fs::read(dir.path().join("ca.pem")).unwrap();
        let server_cert = std::fs::read(dir.path().join("bob.pem")).unwrap();
        let alice_cert = std::fs::read(dir.path().join("alice.pem")).unwrap();
        let alice_cert = CertificateDer::from_pem_slice(&alice_cert).unwrap();
        let alice_pin: [u8; 32] = Sha256::digest(alice_cert.as_ref()).into();
        let server_key = std::fs::read(dir.path().join("bob.key")).unwrap();
        let server_cert = CertificateDer::from_pem_slice(&server_cert).unwrap();
        let server_pin: String = Sha256::digest(server_cert.as_ref())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_slice(&ca).unwrap())
            .unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
            Arc::new(roots),
            provider.clone(),
        )
        .build()
        .unwrap();
        let server = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_client_cert_verifier(verifier)
            .with_single_cert(
                vec![server_cert],
                PrivateKeyDer::from_pem_slice(&server_key).unwrap(),
            )
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let unix_path = dir.path().join("ordering.sock");
        let unix_listener = tokio::net::UnixListener::bind(&unix_path).unwrap();
        let server = Arc::new(server);
        let unix_server = tokio::spawn({
            let server = server.clone();
            async move {
                let (socket, _) = unix_listener.accept().await.unwrap();
                assert_eq!(socket.peer_cred().unwrap().uid(), unsafe {
                    libc::geteuid()
                });
                let mut stream = tokio_rustls::TlsAcceptor::from(server)
                    .accept(socket)
                    .await
                    .unwrap();
                let client = stream
                    .get_ref()
                    .1
                    .peer_certificates()
                    .unwrap()
                    .first()
                    .unwrap();
                assert_eq!(Sha256::digest(client.as_ref()).as_slice(), &alice_pin);
                let mut request = [0u8; 4096];
                let count = stream.read(&mut request).await.unwrap();
                assert!(std::str::from_utf8(&request[..count])
                    .unwrap()
                    .starts_with("GET /v1/rooms/persistent/shared "));
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}").await.unwrap();
                stream.shutdown().await.unwrap();
            }
        });
        let server_task = tokio::spawn(async move {
            let acceptor = tokio_rustls::TlsAcceptor::from(server);
            let mut request = [0u8; 4096];
            for expected in [
                "GET /v1/rooms/persistent/shared/transcript",
                "GET /v1/rooms/persistent/shared ",
                "POST /v1/rooms/persistent/shared/replication/cancel",
            ] {
                let (socket, _) = listener.accept().await.unwrap();
                let mut stream = acceptor.accept(socket).await.unwrap();
                let client = stream
                    .get_ref()
                    .1
                    .peer_certificates()
                    .unwrap()
                    .first()
                    .unwrap();
                assert_eq!(Sha256::digest(client.as_ref()).as_slice(), &alice_pin);
                let mut bytes = Vec::new();
                loop {
                    let count = stream.read(&mut request).await.unwrap();
                    assert!(count > 0);
                    bytes.extend_from_slice(&request[..count]);
                    if let Some(header_end) = bytes.windows(4).position(|part| part == b"\r\n\r\n")
                    {
                        let headers = std::str::from_utf8(&bytes[..header_end]).unwrap();
                        let length = headers
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .and_then(|value| value.parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if bytes.len() >= header_end + 4 + length {
                            assert!(headers.starts_with(expected));
                            if expected.starts_with("POST") {
                                let value: serde_json::Value = serde_json::from_slice(
                                    &bytes[header_end + 4..header_end + 4 + length],
                                )
                                .unwrap();
                                assert_eq!(value["event_id"], "42".repeat(32));
                                assert_eq!(value["body"], "original exact body");
                                assert_eq!(value["expected_member"], "alice");
                                assert_eq!(value["expected_user_id"], 7);
                            }
                            break;
                        }
                    }
                }
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}").await.unwrap();
                stream.shutdown().await.unwrap();
            }
            let (socket, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(socket).await.unwrap();
            let count = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut request))
                .await
                .unwrap();
            assert!(
                matches!(count, Ok(0) | Err(_)),
                "HTTP bytes sent before pin validation"
            );
        });
        let args = |pin: String, operation| DirectRoom {
            address: Some(address),
            socket: None,
            server_name: "ocean-room.test".into(),
            ca: dir.path().join("ca.pem"),
            cert: dir.path().join("alice.pem"),
            key: dir.path().join("alice.key"),
            server_pin: pin,
            operation,
        };
        let mut output = Vec::new();
        execute(
            args(
                server_pin.clone(),
                Operation::Transcript {
                    room: "shared".into(),
                    after_seq: None,
                },
            ),
            true,
            &mut std::io::empty(),
            &mut output,
        )
        .await
        .unwrap();
        assert_eq!(output, br#"{"ok":true}"#);
        execute(
            args(
                server_pin.clone(),
                Operation::Open {
                    room: "shared".into(),
                },
            ),
            true,
            &mut std::io::empty(),
            &mut Vec::new(),
        )
        .await
        .unwrap();
        let mut unix_args = args(
            server_pin.clone(),
            Operation::Open {
                room: "shared".into(),
            },
        );
        unix_args.address = None;
        unix_args.socket = Some(unix_path);
        execute(unix_args, false, &mut std::io::empty(), &mut Vec::new())
            .await
            .unwrap();
        execute(
            args(
                server_pin,
                Operation::Cancel {
                    room: "shared".into(),
                    event_id: "42".repeat(32),
                    member: "alice".into(),
                    user_id: 7,
                },
            ),
            true,
            &mut std::io::Cursor::new(b"original exact body"),
            &mut Vec::new(),
        )
        .await
        .unwrap();
        assert!(execute(
            args(
                "00".repeat(32),
                Operation::Open {
                    room: "shared".into()
                }
            ),
            true,
            &mut std::io::empty(),
            &mut Vec::new()
        )
        .await
        .is_err());
        tokio::time::timeout(Duration::from_secs(3), server_task)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), unix_server)
            .await
            .unwrap()
            .unwrap();
    }
}
