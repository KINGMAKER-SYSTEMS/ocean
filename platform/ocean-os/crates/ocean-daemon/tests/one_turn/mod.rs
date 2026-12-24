//! The real daemon on a folder of its own, for one turn of the fake provider.

use std::{
    fs::OpenOptions,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use serde_json::{json, Value};

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Start a daemon on `root`, run one turn of the fake provider through it, stop
/// it normally and return what its output file, `daemon.log`, holds then.
/// `configure` may change how it starts.
pub async fn serve_one_turn(root: &Path, configure: impl FnOnce(&mut Command)) -> String {
    let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = reservation.local_addr().unwrap();
    drop(reservation);
    let log = root.join("daemon.log");
    let output = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .unwrap();
    let member = format!("fixture-{}", uuid::Uuid::new_v4());
    let mut command = Command::new(env!("CARGO_BIN_EXE_ocean-daemon"));
    command.env_clear();
    for key in ["PATH", "TMPDIR"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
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
        .stderr(output);
    configure(&mut command);
    let mut daemon = Daemon(command.spawn().unwrap());

    let base = format!("http://{address}");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let get = async |path: &str| -> Option<Value> {
        let response = client.get(format!("{base}{path}")).send().await.ok()?;
        response.error_for_status().unwrap().json().await.ok()
    };
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            assert!(
                daemon.0.try_wait().unwrap().is_none(),
                "fixture daemon exited"
            );
            if let Some(identity) = get("/v1/identity").await {
                assert_eq!(identity["member_id"], member, "not the fixture daemon");
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("fixture daemon startup");
    assert_eq!(get("/health").await.unwrap()["ok"], true);

    let turn: Value = client
        .post(format!("{base}/v1/agent/turns"))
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
        while get(&session).await.unwrap()["session"]["last_turn_status"] != "completed" {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the turn never completed");

    // SAFETY: the daemon is a child that nobody waited for yet.
    let asked = unsafe { libc::kill(daemon.0.id() as libc::pid_t, libc::SIGTERM) };
    assert_eq!(asked, 0);
    tokio::time::timeout(Duration::from_secs(60), async {
        while daemon.0.try_wait().unwrap().is_none() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the daemon never stopped");
    std::fs::read_to_string(log).unwrap()
}

pub fn fixture_root(fixture: &tempfile::TempDir) -> PathBuf {
    // The daemon rejects a `cwd` containing symlinks (macOS /var).
    let root = fixture.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("config")).unwrap();
    root
}
