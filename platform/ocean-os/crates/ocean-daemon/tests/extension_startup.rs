//! The real daemon and its extensions. It starts and runs a turn whatever its
//! extension folder holds, leaves no extension files where no extension was
//! ever installed, and runs one that a terminal on its machine installs.
#![cfg(unix)]

use std::{
    fs::File,
    os::unix::fs::PermissionsExt as _,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

use serde_json::{json, Value};

const RECOVERY_FAILED: &str = "extension registry startup recovery failed";

struct Daemon {
    process: Child,
    base: String,
    client: reqwest::Client,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Daemon {
    async fn get(&self, path: &str) -> Option<Value> {
        let response = self.client.get(format!("{}{path}", self.base));
        let response = response.send().await.ok()?;
        response.error_for_status().unwrap().json().await.ok()
    }
}

/// Start a daemon on `root` that logs to `daemon.log`, and wait until it serves.
async fn start(root: &Path) -> Daemon {
    let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = reservation.local_addr().unwrap();
    drop(reservation);
    let output = File::create(root.join("daemon.log")).unwrap();
    let member = format!("fixture-{}", uuid::Uuid::new_v4());
    let mut command = Command::new(env!("CARGO_BIN_EXE_ocean-daemon"));
    command.env_clear();
    for key in ["PATH", "TMPDIR"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let mut daemon = Daemon {
        process: command
            .env("HOME", root)
            .env("XDG_CONFIG_HOME", root.join("xdg"))
            .env("OCEAN_CONFIG_DIR", root.join("config"))
            .env("OCEAN_AUTH_FILE", root.join("auth.json"))
            .env("OCEAN_CODEX_AUTH_FILE", root.join("codex-auth.json"))
            .env("CLAUDE_CONFIG_DIR", root.join("claude"))
            .env("OCEAN_MEMBER_ID", &member)
            .env("OCEAN_BIND", address.to_string())
            .env("OCEAN_UNSUPERVISED", "1")
            .env("OCEAN_LONGHOUSE_MODE", "disabled")
            .env("OCEAN_MODEL", "fake-ok")
            // Never fall back to a real provider.
            .env("OCEAN_PROVIDER_FALLBACK", "fake-ok")
            .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap())
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(output.try_clone().unwrap())
            .stderr(output)
            .spawn()
            .unwrap(),
        base: format!("http://{address}"),
        client: reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap(),
    };
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            assert!(
                daemon.process.try_wait().unwrap().is_none(),
                "fixture daemon exited"
            );
            if let Some(identity) = daemon.get("/v1/identity").await {
                assert_eq!(identity["member_id"], member, "not the fixture daemon");
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("fixture daemon startup");
    assert_eq!(daemon.get("/health").await.unwrap()["ok"], true);
    daemon
}

/// Start a daemon on `root`, run one turn of the fake provider through it, stop
/// it and return what it logged.
async fn serve_one_turn(root: &Path) -> String {
    let daemon = start(root).await;
    let turn: Value = daemon
        .client
        .post(format!("{}/v1/agent/turns", daemon.base))
        .json(&json!({"prompt": "ping", "cwd": root, "client_type": "test"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(turn["ok"], true, "{turn}");
    let session = format!("/v1/sessions/{}", turn["session_id"].as_str().unwrap());
    tokio::time::timeout(Duration::from_secs(30), async {
        while daemon.get(&session).await.unwrap()["session"]["last_turn_status"] != "completed" {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the turn never completed");
    drop(daemon);
    std::fs::read_to_string(root.join("daemon.log")).unwrap()
}

fn fixture_root(fixture: &tempfile::TempDir) -> std::path::PathBuf {
    // The daemon rejects a `cwd` containing symlinks (macOS /var).
    let root = fixture.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("config")).unwrap();
    root
}

#[tokio::test]
async fn a_malformed_journal_does_not_keep_the_daemon_from_serving() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture_root(&fixture);
    let extensions = root.join("config/extensions");
    std::fs::create_dir_all(extensions.join("transactions")).unwrap();
    std::fs::write(extensions.join(".state.lock"), "").unwrap();
    let journal = extensions.join(format!("transactions/{}.json", uuid::Uuid::new_v4()));
    std::fs::write(&journal, "{malformed").unwrap();

    let log = serve_one_turn(&root).await;
    let warning = log.lines().find(|line| line.contains(RECOVERY_FAILED));
    let warning = warning.unwrap_or_else(|| panic!("no recovery warning in {log}"));
    assert!(warning.contains("registry_recovery_required"), "{warning}");
    assert_eq!(std::fs::read(&journal).unwrap(), b"{malformed");
}

#[tokio::test]
async fn a_daemon_without_extensions_creates_no_extension_files() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture_root(&fixture);
    let log = serve_one_turn(&root).await;
    assert!(!log.contains(RECOVERY_FAILED), "{log}");
    let created: Vec<_> = std::fs::read_dir(root.join("config"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains("extensions"))
        .collect();
    assert!(created.is_empty(), "{created:?}");
}

/// The daemon made the key and sees who calls. That is all a terminal on its
/// machine needs, and the extension ends with the daemon.
#[tokio::test]
async fn a_local_terminal_installs_and_runs_an_extension() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture_root(&fixture);
    let package = root.join("package");
    std::fs::create_dir(&package).unwrap();
    std::fs::write(
        package.join("ocean-extension.toml"),
        r#"schema_version = 1
id = "example.noop"
name = "Noop"
version = "1.0.0"
min_ocean_version = "0.1.0"

[[services]]
id = "lifecycle"
entry = "service"
events = []
restart = "on-failure"
"#,
    )
    .unwrap();
    let service = package.join("service");
    let script = include_str!("fixtures/extension-registry/lifecycle-service.sh");
    std::fs::write(&service, script).unwrap();
    std::fs::set_permissions(&service, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut daemon = start(&root).await;
    let key = std::fs::read_to_string(root.join("config/operator.key")).unwrap();
    let change = async |path: &str, body: &Value| -> Value {
        let request = daemon.client.post(format!("{}{path}", daemon.base));
        let request = request.header("x-ocean-operator", key.trim()).json(body);
        let answer: Value = request.send().await.unwrap().json().await.unwrap();
        assert_eq!(answer["ok"], true, "{answer}");
        answer
    };
    let source = json!({"kind": "local-path", "path": package});
    let install = json!({"expected_state_revision": 0, "source": source});
    let installed = change("/v1/extensions/install", &install).await;
    let mut trust = json!({
        "expected_state_revision": 1,
        "digest": installed["mutation"]["digest"],
        "service_grants": [
            {"service_id": "lifecycle", "native_process_ack": true, "secret_bindings": []}
        ],
    });
    let preview = change("/v1/extensions/example.noop/trust", &trust).await;
    trust["confirm_grant_diff"] = preview["preview"]["confirmation"].clone();
    change("/v1/extensions/example.noop/trust", &trust).await;
    let enable = json!({"expected_state_revision": 2, "scope": {"kind": "global"}});
    change("/v1/extensions/example.noop/enable", &enable).await;

    let status = "/v1/extensions/example.noop/status";
    let pid = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let service = daemon.get(status).await.unwrap()["services"][0].take();
            if service["state"] == "healthy" {
                break service["pid"].as_i64().unwrap() as libc::pid_t;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the service never became healthy");

    // SAFETY: the daemon is this test's own child, and signal 0 delivers nothing.
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
    unsafe { libc::kill(daemon.process.id() as libc::pid_t, libc::SIGTERM) };
    let ended = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let Some(ended) = daemon.process.try_wait().unwrap() {
                break ended;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the daemon never stopped");
    assert!(ended.success(), "{ended}");
    assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "the service outlived it");
}
