//! The real daemon and its extensions. It starts and runs a turn whatever its
//! extension folder holds, leaves no extension files where no extension was
//! ever installed, and runs one that a terminal on its machine installs.
#![cfg(unix)]

mod fixture_daemon;

use std::{os::unix::fs::PermissionsExt as _, time::Duration};

use fixture_daemon::{fixture_root, serve_one_turn, start};
use serde_json::{json, Value};

const RECOVERY_FAILED: &str = "extension registry startup recovery failed";

#[tokio::test]
async fn a_malformed_journal_does_not_keep_the_daemon_from_serving() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture_root(&fixture);
    let extensions = root.join("config/extensions");
    std::fs::create_dir_all(extensions.join("transactions")).unwrap();
    std::fs::write(extensions.join(".state.lock"), "").unwrap();
    let journal = extensions.join(format!("transactions/{}.json", uuid::Uuid::new_v4()));
    std::fs::write(&journal, "{malformed").unwrap();

    let log = serve_one_turn(&root, |_| ()).await;
    let warning = log.lines().find(|line| line.contains(RECOVERY_FAILED));
    let warning = warning.unwrap_or_else(|| panic!("no recovery warning in {log}"));
    assert!(warning.contains("registry_recovery_required"), "{warning}");
    assert_eq!(std::fs::read(&journal).unwrap(), b"{malformed");
}

#[tokio::test]
async fn a_daemon_without_extensions_creates_no_extension_files() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture_root(&fixture);
    let log = serve_one_turn(&root, |_| ()).await;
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

    let mut daemon = start(&root, |_| ()).await;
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

    // SAFETY: signal 0 delivers nothing.
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
    let ended = daemon.stop().await;
    assert!(ended.success(), "{ended}");
    assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "the service outlived it");
}
