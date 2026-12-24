use serde_json::{json, Value};
use std::{
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

/// The built daemon in a home of its own, without credentials.
pub struct Daemon {
    pub child: Child,
    pub base: String,
    pub client: reqwest::Client,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    /// Start in a home of its own, with `text` as `ocean.toml`.
    pub async fn start(root: &Path, text: &str) -> Self {
        let config = root.join("config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("ocean.toml"), text).unwrap();
        let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = reservation.local_addr().unwrap();
        drop(reservation);
        let member = format!("fixture-{}", uuid::Uuid::new_v4());
        let mut command = Command::new(env!("CARGO_BIN_EXE_ocean-daemon"));
        command.env_clear();
        for key in ["PATH", "SYSTEMROOT", "TMPDIR", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let mut child = command
            .env("HOME", root)
            .env("USERPROFILE", root)
            .env("XDG_CONFIG_HOME", root.join("xdg"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("OCEAN_CONFIG_DIR", &config)
            .env("OCEAN_AUTH_FILE", root.join("auth.json"))
            .env("OCEAN_CODEX_AUTH_FILE", root.join("codex-auth.json"))
            .env("CLAUDE_CONFIG_DIR", root.join("claude"))
            .env("OCEAN_MEMBER_ID", &member)
            .env("OCEAN_BIND", address.to_string())
            .env("OCEAN_UNSUPERVISED", "1")
            .env("OCEAN_SHUTDOWN_GRACE_SECS", "1")
            .env("OCEAN_LONGHOUSE_MODE", "disabled")
            .env("OCEAN_MODEL", "fake-ok")
            .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap())
            .current_dir(root)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let base = format!("http://{address}");
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                assert!(child.try_wait().unwrap().is_none(), "the daemon exited");
                if let Ok(response) = client.get(format!("{base}/v1/identity")).send().await {
                    let identity: Value = response.json().await.unwrap();
                    assert_eq!(identity["member_id"], member, "not the fixture daemon");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the daemon starts");
        Self {
            child,
            base,
            client,
        }
    }

    pub async fn prompt(&self, cwd: &Path) -> Value {
        let request = self
            .client
            .post(format!("{}/v1/prompt", self.base))
            .json(&json!({"prompt": "hello", "cwd": cwd}));
        request.send().await.unwrap().json().await.unwrap()
    }
}
