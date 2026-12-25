//! The real daemon on a folder of its own, with the fake provider.

// Each test file compiles this and uses a part of it.
#![allow(dead_code)]

#[path = "../loopback/mod.rs"]
mod loopback;

use std::{
    fs::OpenOptions,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::Duration,
};

use serde_json::{json, Value};

pub struct Daemon {
    process: Child,
    pub base: String,
    pub client: reqwest::Client,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Daemon {
    pub fn id(&self) -> u32 {
        self.process.id()
    }

    pub async fn get(&self, path: &str) -> Option<Value> {
        let response = self.client.get(format!("{}{path}", self.base));
        let response = response.send().await.ok()?;
        response.error_for_status().unwrap().json().await.ok()
    }

    /// Run a turn in `cwd` and return how it ended.
    pub async fn prompt(&self, cwd: &Path) -> Value {
        let request = self.client.post(format!("{}/v1/prompt", self.base));
        let request = request.json(&json!({"prompt": "hello", "cwd": cwd}));
        request.send().await.unwrap().json().await.unwrap()
    }

    /// Run a turn in `cwd` the way an app does, until it is saved as completed.
    pub async fn turn(&self, cwd: &Path) {
        let turn = self.client.post(format!("{}/v1/agent/turns", self.base));
        let turn = turn.json(&json!({"prompt": "ping", "cwd": cwd, "client_type": "test"}));
        let turn: Value = turn.send().await.unwrap().json().await.unwrap();
        assert_eq!(turn["ok"], true, "{turn}");
        let session = format!("/v1/sessions/{}", turn["session_id"].as_str().unwrap());
        tokio::time::timeout(Duration::from_secs(30), async {
            while self.get(&session).await.unwrap()["session"]["last_turn_status"] != "completed" {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the turn never completed");
    }

    /// Ask the daemon to stop, as a supervisor does, and wait until it ended.
    #[cfg(unix)]
    pub async fn stop(&mut self) -> ExitStatus {
        // SAFETY: the daemon is a child that nobody waited for yet.
        let asked = unsafe { libc::kill(self.process.id() as libc::pid_t, libc::SIGTERM) };
        assert_eq!(asked, 0);
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if let Some(ended) = self.process.try_wait().unwrap() {
                    break ended;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the daemon never stopped")
    }
}

/// Start a daemon on `root` whose output goes to `daemon.log` there, and wait
/// until it serves. `configure` may change how it starts.
pub async fn start(root: &Path, configure: impl FnOnce(&mut Command)) -> Daemon {
    let address = loopback::free_address();
    let output = OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("daemon.log"))
        .unwrap();
    let member = format!("fixture-{}", uuid::Uuid::new_v4());
    let mut command = Command::new(env!("CARGO_BIN_EXE_ocean-daemon"));
    command.env_clear();
    for key in ["PATH", "TMPDIR", "SYSTEMROOT", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
        .env("HOME", root)
        .env("USERPROFILE", root)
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
    let mut daemon = Daemon {
        process: command.spawn().unwrap(),
        base: format!("http://{address}"),
        client: reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap(),
    };
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            if let Some(status) = daemon.process.try_wait().unwrap() {
                let log = std::fs::read_to_string(root.join("daemon.log")).unwrap();
                panic!("the fixture daemon ended with {status}: {log}");
            }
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

/// [`start`] a daemon with `settings` as its `ocean.toml`. It waits only a
/// second for its turns when it stops.
pub async fn start_with_settings(root: &Path, settings: &str) -> Daemon {
    std::fs::write(root.join("config/ocean.toml"), settings).unwrap();
    start(root, |command| {
        command.env("OCEAN_SHUTDOWN_GRACE_SECS", "1");
    })
    .await
}

/// [`start`] a daemon, run one turn through it, stop it and return what
/// `daemon.log` holds then.
#[cfg(unix)]
pub async fn serve_one_turn(root: &Path, configure: impl FnOnce(&mut Command)) -> String {
    let mut daemon = start(root, configure).await;
    daemon.turn(root).await;
    daemon.stop().await;
    std::fs::read_to_string(root.join("daemon.log")).unwrap()
}

pub fn fixture_root(fixture: &tempfile::TempDir) -> PathBuf {
    // The daemon rejects a `cwd` containing symlinks (macOS /var).
    let root = fixture.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("config")).unwrap();
    root
}
