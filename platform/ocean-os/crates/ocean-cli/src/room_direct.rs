//! Direct, pinned mTLS Room client. Authority remains at the ordering daemon.
use anyhow::ensure;
use clap::{Args, Subcommand};
use std::{
    io::{Read, Write},
    net::SocketAddr,
    path::PathBuf,
};

const MAX_BODY: usize = 4 * 1024 * 1024;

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
    use ocean_room_client::{Config, Operation as Request, Target};
    let target = match (args.address, args.socket) {
        (Some(address), None) => Target::Tailnet(address),
        (None, Some(path)) => Target::Unix(path),
        _ => anyhow::bail!("select one direct ordering transport"),
    };
    let config = Config {
        target,
        server_name: args.server_name,
        ca: args.ca,
        cert: args.cert,
        key: args.key,
        server_pin: args.server_pin,
        client_pin: None,
    };
    let operation = match args.operation {
        Operation::Open { room } => Request::Open { room },
        Operation::Transcript { room, after_seq } => Request::Transcript { room, after_seq },
        Operation::Events { room, after_seq } => Request::Events { room, after_seq },
        Operation::Receipt { room, event_id } => Request::Receipt { room, event_id },
        Operation::Submit {
            room,
            event_id,
            member,
            user_id,
        } => Request::Submit {
            room,
            event_id,
            member,
            user_id,
            body: stdin_body(input)?,
        },
        Operation::Cancel {
            room,
            event_id,
            member,
            user_id,
        } => Request::Cancel {
            room,
            event_id,
            member,
            user_id,
            body: stdin_body(input)?,
        },
        Operation::Work {
            room,
            event_id,
            job_id,
            repo,
            harness,
            member,
            user_id,
        } => Request::Work {
            room,
            event_id,
            job_id,
            repo,
            harness,
            member,
            user_id,
            body: stdin_body(input)?,
        },
    };
    #[cfg(test)]
    let mut response = if allow_test_loopback {
        ocean_room_client::send_fixture(&config, operation).await?
    } else {
        ocean_room_client::send(&config, operation).await?
    };
    #[cfg(not(test))]
    let mut response = {
        let _ = allow_test_loopback;
        ocean_room_client::send(&config, operation).await?
    };
    while let Some(bytes) = response.next_chunk().await? {
        output.write_all(&bytes)?;
        output.flush()?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ocean_room_client::{valid_address, valid_event_id};
    use rustls::{
        pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
        RootCertStore,
    };
    use sha2::{Digest, Sha256};
    use std::{path::Path, sync::Arc, time::Duration};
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
