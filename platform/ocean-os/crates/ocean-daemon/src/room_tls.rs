//! Direct mutual TLS for a room connection. Authorization is not yet hosted:
//! callers must bind certificate pins to current enrollment and roster authority
//! on every operation, and enforce a revocation fence before exposing data.
#![allow(dead_code)]

use anyhow::{ensure, Context};
use rustls::{
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName},
    RootCertStore,
};
use sha2::{Digest, Sha256};
use std::{io::Read, path::Path, sync::Arc, time::Duration};
use tokio::net::TcpStream;
use zeroize::Zeroizing;

const MAX_PEM_BYTES: u64 = 64 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Hash of the exact certificate DER that authenticated this TLS connection.
/// This is a credential pin, not a Tailscale node identity by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CertificatePin([u8; 32]);

impl CertificatePin {
    pub(crate) fn parse(hex: &str) -> anyhow::Result<Self> {
        ensure!(
            hex.len() == 64 && hex.bytes().all(|c| c.is_ascii_hexdigit()),
            "invalid certificate pin"
        );
        let mut result = [0u8; 32];
        for (i, pair) in hex.as_bytes().chunks_exact(2).enumerate() {
            let digit = |c: u8| -> u8 {
                if c.is_ascii_digit() {
                    c - b'0'
                } else {
                    c.to_ascii_lowercase() - b'a' + 10
                }
            };
            result[i] = digit(pair[0]) * 16 + digit(pair[1]);
        }
        Ok(Self(result))
    }

    pub(crate) fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    fn from_certificate(cert: &CertificateDer<'_>) -> Self {
        Self(Sha256::digest(cert.as_ref()).into())
    }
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
        anyhow::bail!("TLS private key custody is unsupported on this platform");
    }
    let file = options.open(path).context("open room TLS material")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_PEM_BYTES,
        "invalid room TLS file"
    );
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::MetadataExt;
        ensure!(metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o077 == 0 && metadata.nlink() == 1,
            "room TLS private key must be owned by this user with no group/other access and one link");
    }
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(MAX_PEM_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_PEM_BYTES,
        "room TLS file too large"
    );
    Ok(bytes)
}

/// A local node's key and certificate, plus CA roots used for peer verification.
/// A common CA is insufficient authorization: the peer's leaf must also be
/// pinned to an explicitly enrolled node, and that enrollment kept fresh.
#[derive(Clone)]
pub(crate) struct RoomTls {
    client: Arc<rustls::ClientConfig>,
    server: Arc<rustls::ServerConfig>,
    local_pin: CertificatePin,
}

impl RoomTls {
    pub(crate) fn load(ca: &Path, certificate: &Path, private_key: &Path) -> anyhow::Result<Self> {
        let ca_bytes = read_pem(ca, false)?;
        let cert_bytes = read_pem(certificate, false)?;
        let key_bytes = read_pem(private_key, true)?;
        let mut roots = RootCertStore::empty();
        let cas = CertificateDer::pem_slice_iter(&ca_bytes).collect::<Result<Vec<_>, _>>()?;
        ensure!(!cas.is_empty(), "empty room TLS CA");
        for ca in cas {
            roots.add(ca)?;
        }
        let certs = CertificateDer::pem_slice_iter(&cert_bytes).collect::<Result<Vec<_>, _>>()?;
        ensure!(!certs.is_empty(), "empty room TLS certificate chain");
        let local_pin = CertificatePin::from_certificate(&certs[0]);
        let key = PrivateKeyDer::from_pem_slice(&key_bytes)?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
            Arc::new(roots.clone()),
            provider.clone(),
        )
        .build()?;
        let mut server = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()?
            .with_client_cert_verifier(verifier)
            .with_single_cert(certs.clone(), key.clone_key())?;
        let mut client = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_client_auth_cert(certs, key)?;
        // Require a fresh certificate proof on every new connection. Session
        // resumption is not a substitute for live authorization or revocation.
        server.send_tls13_tickets = 0;
        server.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
        client.resumption = rustls::client::Resumption::disabled();
        Ok(Self {
            client: Arc::new(client),
            server: Arc::new(server),
            local_pin,
        })
    }

    /// Pin of the certificate presented by this node on outbound connections.
    pub(crate) fn local_pin(&self) -> &CertificatePin {
        &self.local_pin
    }

    pub(crate) async fn accept(
        &self,
        socket: TcpStream,
    ) -> anyhow::Result<(tokio_rustls::server::TlsStream<TcpStream>, CertificatePin)> {
        let stream = tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            tokio_rustls::TlsAcceptor::from(self.server.clone()).accept(socket),
        )
        .await??;
        let cert = stream
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|chain| chain.first())
            .context("missing authenticated client certificate")?;
        let pin = CertificatePin::from_certificate(cert);
        Ok((stream, pin))
    }

    /// The supplied pin must come from trusted enrollment for the expected node.
    /// No HTTP request bytes are sent until both PKI and the exact pin pass.
    pub(crate) async fn connect(
        &self,
        socket: TcpStream,
        server_name: String,
        expected: &CertificatePin,
    ) -> anyhow::Result<tokio_rustls::client::TlsStream<TcpStream>> {
        let name = ServerName::try_from(server_name).context("invalid room TLS server name")?;
        let stream = tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            tokio_rustls::TlsConnector::from(self.client.clone()).connect(name, socket),
        )
        .await??;
        let cert = stream
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|chain| chain.first())
            .context("missing authenticated server certificate")?;
        ensure!(
            CertificatePin::from_certificate(cert) == *expected,
            "room TLS server pin mismatch"
        );
        Ok(stream)
    }
}

/// Owns a duplicate of the accepted connection socket. Shutting it down
/// affects the exact TLS connection, even if its response body is stalled.
#[derive(Debug)]
pub(crate) struct ConnectionCloser {
    #[cfg(unix)]
    fd: std::os::fd::OwnedFd,
}

impl ConnectionCloser {
    pub(crate) fn capture(socket: &TcpStream) -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::fd::{AsRawFd, FromRawFd};
            // SAFETY: the borrowed socket is live; F_DUPFD_CLOEXEC returns a
            // new independently owned descriptor, checked before ownership.
            let fd = unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Self {
                fd: unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) },
            })
        }
        #[cfg(not(unix))]
        {
            let _ = socket;
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "room connection shutdown unsupported",
            ))
        }
    }

    pub(crate) fn close(&self) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: the descriptor is owned and remains live for this call.
            if unsafe { libc::shutdown(self.fd.as_raw_fd(), libc::SHUT_RDWR) } == 0 {
                return Ok(());
            }
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ENOTCONN) {
                Ok(())
            } else {
                Err(error)
            }
        }
        #[cfg(not(unix))]
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "room connection shutdown unsupported",
        ))
    }
}

/// The certificate digest comes exclusively from the accepted TLS stream.
/// It is not sufficient authorization until enrolled under the room fence.
#[derive(Clone, Debug)]
pub(crate) struct RoomConnectionInfo {
    pub(crate) remote: std::net::SocketAddr,
    pub(crate) certificate: Option<CertificatePin>,
    pub(crate) closer: Option<Arc<ConnectionCloser>>,
}

pub(crate) struct RoomTlsListener {
    listener: tokio::net::TcpListener,
    tls: RoomTls,
    handshakes: tokio::task::JoinSet<
        Option<(
            tokio_rustls::server::TlsStream<TcpStream>,
            RoomConnectionInfo,
        )>,
    >,
}

impl RoomTlsListener {
    pub(crate) fn new(listener: tokio::net::TcpListener, tls: RoomTls) -> Self {
        Self {
            listener,
            tls,
            handshakes: tokio::task::JoinSet::new(),
        }
    }
}

impl axum::serve::Listener for RoomTlsListener {
    type Io = tokio_rustls::server::TlsStream<TcpStream>;
    type Addr = RoomConnectionInfo;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            tokio::select! {
                accepted = self.listener.accept(), if self.handshakes.len() < 64 => {
                    match accepted {
                        Ok((socket, remote)) => {
                            let tls = self.tls.clone();
                            self.handshakes.spawn(async move {
                                let (stream, certificate) = tls.accept(socket).await.ok()?;
                                let closer = Arc::new(ConnectionCloser::capture(stream.get_ref().0).ok()?);
                                Some((stream, RoomConnectionInfo { remote, certificate: Some(certificate), closer: Some(closer) }))
                            });
                        }
                        Err(error) => {
                            tracing::warn!(%error, "room TLS listener accept failed");
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                }
                finished = self.handshakes.join_next(), if !self.handshakes.is_empty() => {
                    if let Some(Ok(Some(connection))) = finished { return connection; }
                }
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(RoomConnectionInfo {
            remote: self.listener.local_addr()?,
            certificate: None,
            closer: None,
        })
    }
}

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, RoomTlsListener>>
    for RoomConnectionInfo
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, RoomTlsListener>) -> Self {
        stream.remote_addr().clone()
    }
}

/// Attach the observed socket address for existing guards. The independently
/// verified pin remains in `ConnectInfo<RoomConnectionInfo>` for the future
/// authoritative per-operation enrollment check.
pub(crate) async fn attach_socket_info(
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if let Some(info) = request
        .extensions()
        .get::<axum::extract::ConnectInfo<RoomConnectionInfo>>()
        .cloned()
    {
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(info.0.remote));
    }
    next.run(request).await
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn certificate_pin_parser_rejects_partial_and_nonhex() {
        assert_eq!(
            CertificatePin::parse(&"ab".repeat(32)).unwrap().0,
            [0xab; 32]
        );
        assert_eq!(
            CertificatePin::parse(&"AB".repeat(32)).unwrap().0,
            [0xab; 32]
        );
        assert!(CertificatePin::parse(&"ab".repeat(31)).is_err());
        assert!(CertificatePin::parse(&"zz".repeat(32)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn private_key_must_have_safe_file_custody() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("key");
        std::fs::write(&key, "key").unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_pem(&key, true).is_err());
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(&*read_pem(&key, true).unwrap(), b"key");
        let link = dir.path().join("link");
        symlink(&key, &link).unwrap();
        assert!(read_pem(&link, true).is_err());
        std::fs::remove_file(link).unwrap();
        std::fs::hard_link(&key, dir.path().join("hardlink")).unwrap();
        assert!(read_pem(&key, true).is_err());
    }

    #[cfg(unix)]
    fn openssl(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("openssl")
            .current_dir(dir)
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "openssl fixture generation failed");
    }

    #[cfg(unix)]
    pub(crate) fn fixture() -> (
        tempfile::TempDir,
        RoomTls,
        RoomTls,
        CertificatePin,
        CertificatePin,
    ) {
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
            let req = format!("{name}.csr");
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
                    &req,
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
                    &req,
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
            // macOS LibreSSL emits a legacy EC key here. Normalize the test
            // fixture to unencrypted PKCS#8, which ring accepts on every host.
            let pkcs8 = format!("{name}.pk8");
            openssl(
                dir.path(),
                &["pkcs8", "-topk8", "-nocrypt", "-in", &key, "-out", &pkcs8],
            );
            std::fs::rename(dir.path().join(pkcs8), dir.path().join(&key)).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path().join(key), std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }
        let load = |name: &str| {
            RoomTls::load(
                &dir.path().join("ca.pem"),
                &dir.path().join(format!("{name}.pem")),
                &dir.path().join(format!("{name}.key")),
            )
            .unwrap()
        };
        let pin = |name: &str| {
            let bytes = std::fs::read(dir.path().join(format!("{name}.pem"))).unwrap();
            CertificatePin::from_certificate(&CertificateDer::from_pem_slice(&bytes).unwrap())
        };
        let (alice, bob, alice_pin, bob_pin) =
            (load("alice"), load("bob"), pin("alice"), pin("bob"));
        (dir, alice, bob, alice_pin, bob_pin)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mutual_tls_binds_both_live_connection_certificates_and_rejects_wrong_pin() {
        let (_dir, alice, bob, alice_pin, bob_pin) = fixture();
        assert!(!bob.server.session_storage.can_cache());
        assert_eq!(bob.server.send_tls13_tickets, 0);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let (mut stream, pin) = bob.accept(socket).await.unwrap();
            assert_eq!(pin, alice_pin);
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut request = [0; 1];
            stream.read_exact(&mut request).await.unwrap();
            assert_eq!(&request, b"a");
            stream.write_all(b"b").await.unwrap();
            let (socket, _) = listener.accept().await.unwrap();
            let _ = bob.accept(socket).await;
        });
        let socket = TcpStream::connect(address).await.unwrap();
        let mut stream = alice
            .connect(socket, "ocean-room.test".into(), &bob_pin)
            .await
            .unwrap();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        stream.write_all(b"a").await.unwrap();
        let mut response = [0; 1];
        stream.read_exact(&mut response).await.unwrap();
        assert_eq!(&response, b"b");
        let socket = TcpStream::connect(address).await.unwrap();
        assert!(alice
            .connect(socket, "ocean-room.test".into(), &CertificatePin([0; 32]))
            .await
            .is_err());
        server.await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn axum_listener_exposes_only_the_verified_connection_certificate() {
        use axum::{extract::ConnectInfo, routing::get, Router};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (_dir, alice, bob, alice_pin, bob_pin) = fixture();
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = tcp.local_addr().unwrap();
        let listener = RoomTlsListener::new(tcp, bob);
        let app = Router::new()
            .route(
                "/",
                get(move |ConnectInfo(info): ConnectInfo<RoomConnectionInfo>| {
                    let alice_pin = alice_pin.clone();
                    async move {
                        if info.certificate == Some(alice_pin) && info.remote.ip().is_loopback() {
                            "verified"
                        } else {
                            "denied"
                        }
                    }
                }),
            )
            .layer(axum::middleware::from_fn(attach_socket_info));
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<RoomConnectionInfo>(),
            )
            .await
            .unwrap();
        });
        let socket = TcpStream::connect(address).await.unwrap();
        let mut stream = alice
            .connect(socket, "ocean-room.test".into(), &bob_pin)
            .await
            .unwrap();
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        assert!(String::from_utf8_lossy(&response).ends_with("verified"));
        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn revocation_closes_the_exact_stalled_tls_stream_before_commit() {
        use axum::{
            extract::ConnectInfo,
            response::sse::{Event, Sse},
            routing::get,
            Router,
        };
        use std::{
            convert::Infallible,
            sync::atomic::{AtomicBool, Ordering},
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (_dir, alice, bob, alice_pin, bob_pin) = fixture();
        let fence = Arc::new(crate::room_permit::AuthorityFence::for_test());
        let router_fence = fence.clone();
        let pin_bytes = *alice_pin.as_bytes();
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = tcp.local_addr().unwrap();
        let listener = RoomTlsListener::new(tcp, bob);
        let app = Router::new().route(
            "/",
            get(move |ConnectInfo(info): ConnectInfo<RoomConnectionInfo>| {
                let fence = router_fence.clone();
                let expected = alice_pin.clone();
                async move {
                    assert_eq!(info.certificate, Some(expected));
                    let permit = fence
                        .acquire_stream(pin_bytes, info.closer.unwrap(), || true)
                        .await
                        .unwrap()
                        .unwrap();
                    let source =
                        tokio_stream::iter((0..100_000).map(|_| {
                            Ok::<_, Infallible>(Event::default().data("x".repeat(65_536)))
                        }));
                    Sse::new(crate::room_permit::guarded_stream(source, permit, || true))
                }
            }),
        );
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
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut headers = [0u8; 1024];
        let n = tokio::time::timeout(Duration::from_secs(2), client.read(&mut headers))
            .await
            .unwrap()
            .unwrap();
        assert!(std::str::from_utf8(&headers[..n])
            .unwrap()
            .starts_with("HTTP/1.1 200"));
        // Stop reading while the stream has much more data than socket buffers.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let committed = AtomicBool::new(false);
        tokio::time::timeout(
            Duration::from_secs(2),
            fence.revoke(pin_bytes, || {
                committed.store(true, Ordering::SeqCst);
                Ok(())
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(committed.load(Ordering::SeqCst));
        drop(client);
        server.abort();
    }
}
