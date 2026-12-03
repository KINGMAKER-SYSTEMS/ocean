//! Local acceptance fixture only; never linked into the production daemon.
use super::*;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

const CHILD: &str = "two_daemon_acceptance::daemon_child";
const OPT_IN: &str = "OCEAN_TEST_TWO_DAEMON";

pub(super) fn loopback_fixture(addr: SocketAddr) -> bool {
    addr.ip().is_loopback() && addr.port() != 0 && env::var(OPT_IN).as_deref() == Ok(CHILD)
}

#[test]
#[ignore = "child entry point; invoked only by the two-daemon harness"]
fn daemon_child() {
    assert_eq!(env::var(OPT_IN).as_deref(), Ok(CHILD));
    main().unwrap();
}

struct Candidate(Child);
impl Drop for Candidate {
    fn drop(&mut self) {
        // Child::kill/wait target only our unreaped child, never a service name.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(root: &std::path::Path, general: SocketAddr, room: SocketAddr) -> Candidate {
    let log = std::fs::File::create(root.join("daemon.log")).unwrap();
    Candidate(
        Command::new(env::current_exe().unwrap())
            .args(["--exact", CHILD, "--ignored", "--nocapture"])
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap_or_default())
            .env("HOME", root)
            .env("XDG_CONFIG_HOME", root.join("xdg-config"))
            .env("XDG_DATA_HOME", root.join("xdg-data"))
            .env("XDG_STATE_HOME", root.join("xdg-state"))
            .env("OCEAN_CONFIG_DIR", root.join("config"))
            .env("OCEAN_AUTH_FILE", root.join("auth.json"))
            .env("OCEAN_CODEX_AUTH_FILE", root.join("codex-auth.json"))
            .env("OCEAN_DB_PATH", root.join("rooms.db"))
            .env("OCEAN_TITLES_DB_PATH", root.join("titles.db"))
            .env("OCEAN_ROOM_TLS_DIR", root.join("tls"))
            .env("OCEAN_BIND", general.to_string())
            .env("OCEAN_ROOM_BIND", room.to_string())
            .env("OCEAN_UNSUPERVISED", "1")
            .env(OPT_IN, CHILD)
            .current_dir(root)
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log))
            .spawn()
            .unwrap(),
    )
}

async fn room_request(
    tls: &room_tls::RoomTls,
    address: SocketAddr,
    pin: &room_tls::CertificatePin,
    server_name: &str,
) -> String {
    let mut stream = tls
        .connect(
            tokio::net::TcpStream::connect(address).await.unwrap(),
            server_name.to_owned(),
            pin,
        )
        .await
        .unwrap();
    stream
        .write_all(
            format!(
                "GET /v1/rooms/persistent HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    // Servers may close TLS without close_notify after Connection: close.
    let result = stream.read_to_string(&mut response).await;
    assert!(result.is_ok() || response.contains("room_access_denied"));
    response
}

#[tokio::test]
async fn run() {
    let (certs, alice, bob, alice_pin, bob_pin) = room_tls::tests::fixture();
    assert_ne!(
        alice_pin, bob_pin,
        "the two candidate identities must differ"
    );
    let root = tempfile::tempdir().unwrap();
    let roots = [root.path().join("a"), root.path().join("b")];
    // Reserve all four distinct loopback ports until immediately before startup.
    let reservations: Vec<_> = (0..4)
        .map(|_| std::net::TcpListener::bind("127.0.0.1:0").unwrap())
        .collect();
    let ports: Vec<_> = reservations
        .iter()
        .map(|l| l.local_addr().unwrap())
        .collect();
    for (node, name) in roots.iter().zip(["alice", "bob"]) {
        std::fs::create_dir_all(node.join("tls")).unwrap();
        std::fs::copy(certs.path().join("ca.pem"), node.join("tls/ca.pem")).unwrap();
        for (source, dest) in [
            (format!("{name}.pem"), "node.pem"),
            (format!("{name}.key"), "node.key"),
        ] {
            std::fs::copy(certs.path().join(source), node.join("tls").join(dest)).unwrap();
        }
    }
    drop(reservations);
    let mut children = [
        start(&roots[0], ports[0], ports[1]),
        start(&roots[1], ports[2], ports[3]),
    ];
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let result = async {
        for (i, node) in roots.iter().enumerate() {
            let url = format!("http://{}/health", ports[i * 2]);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
            loop {
                assert!(
                    children[i].0.try_wait().unwrap().is_none(),
                    "candidate exited"
                );
                if client
                    .get(&url)
                    .send()
                    .await
                    .is_ok_and(|r| r.status() == StatusCode::OK)
                {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "health readiness timed out"
                );
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let response = client
                .get(format!("http://{}/v1/rooms/persistent", ports[i * 2]))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert!(node.join("rooms.db").is_file());
            assert!(node.join("titles.db").is_file());
        }
        // Each daemon presents its own certificate; the other identity can
        // handshake but cannot bypass the loopback/unenrolled room denial.
        for (tls, address, expected, wrong, client_root) in [
            (&bob, ports[1], &alice_pin, &bob_pin, &roots[1]),
            (&alice, ports[3], &bob_pin, &alice_pin, &roots[0]),
        ] {
            let response = room_request(tls, address, expected, "ocean-room.test").await;
            assert!(response.starts_with("HTTP/1.1 401"), "{response}");
            assert!(response.contains("room_access_denied"));
            assert!(tls
                .connect(
                    tokio::net::TcpStream::connect(address).await.unwrap(),
                    "ocean-room.test".to_owned(),
                    wrong
                )
                .await
                .is_err());
            let client_builder = || {
                reqwest::Client::builder()
                    .no_proxy()
                    .add_root_certificate(
                        reqwest::Certificate::from_pem(
                            &std::fs::read(certs.path().join("ca.pem")).unwrap(),
                        )
                        .unwrap(),
                    )
                    .resolve("ocean-room.test", address)
                    .timeout(Duration::from_secs(2))
            };
            let url = format!(
                "https://ocean-room.test:{}/v1/rooms/persistent",
                address.port()
            );
            // Positive control: identical resolver/CA/SNI, with a client identity.
            // This prevents a DNS or trust failure from masquerading as mTLS denial.
            let mut identity = std::fs::read(client_root.join("tls/node.pem")).unwrap();
            identity.extend(std::fs::read(client_root.join("tls/node.key")).unwrap());
            let authenticated = client_builder()
                .identity(reqwest::Identity::from_pem(&identity).unwrap())
                .build()
                .unwrap();
            assert_eq!(
                authenticated.get(&url).send().await.unwrap().status(),
                StatusCode::UNAUTHORIZED
            );
            let no_certificate = client_builder().build().unwrap();
            assert!(
                no_certificate
                    .get(format!(
                        "https://ocean-room.test:{}/v1/rooms/persistent",
                        address.port()
                    ))
                    .send()
                    .await
                    .is_err(),
                "mTLS must reject a missing client certificate"
            );
        }
    };
    // Print owned logs on assertion failure, then unwind through child cleanup.
    use futures::FutureExt;
    let outcome =
        std::panic::AssertUnwindSafe(tokio::time::timeout(Duration::from_secs(150), result))
            .catch_unwind()
            .await;
    drop(children);
    if !matches!(&outcome, Ok(Ok(()))) {
        for node in &roots {
            eprintln!(
                "{}",
                std::fs::read_to_string(node.join("daemon.log")).unwrap_or_default()
            );
        }
        panic!("two-daemon acceptance failed (see candidate logs above)");
    }
    println!("PASS: two isolated candidate daemons; health 200; room 401; distinct mTLS pins; wrong pin and missing client certificate rejected. Not two-machine acceptance.");
}

/// Read-only future second-machine probe. Never starts or installs a remote process.
#[tokio::test]
#[ignore = "requires explicit owner-controlled peer address and test TLS material"]
async fn probe_peer() {
    let address: SocketAddr = env::var("OCEAN_ACCEPTANCE_PEER_ADDR")
        .expect("literal peer IP:port")
        .parse()
        .unwrap();
    assert!(!address.ip().is_unspecified() && address.port() != 0);
    let dir = std::path::PathBuf::from(
        env::var_os("OCEAN_ACCEPTANCE_TLS_DIR").expect("test TLS directory"),
    );
    let pin = room_tls::CertificatePin::parse(
        &env::var("OCEAN_ACCEPTANCE_PEER_PIN").expect("peer certificate SHA-256 hex"),
    )
    .unwrap();
    let name = env::var("OCEAN_ACCEPTANCE_SERVER_NAME").expect("peer certificate DNS SAN");
    let tls = room_tls::RoomTls::load(
        &dir.join("ca.pem"),
        &dir.join("node.pem"),
        &dir.join("node.key"),
    )
    .unwrap();
    assert_ne!(
        tls.local_pin(),
        &pin,
        "peer must use a distinct certificate identity"
    );
    let response = tokio::time::timeout(
        Duration::from_secs(10),
        room_request(&tls, address, &pin, &name),
    )
    .await
    .unwrap();
    assert!(
        response.starts_with("HTTP/1.1 401"),
        "expected current fail-closed room response: {response}"
    );
    assert!(response.contains("room_access_denied"));
    println!("PASS: distinct pinned peer mTLS identity and current room denial; not shared-room acceptance.");
}
