//! What the real daemon does with mistakes in `ocean.toml`.
use serde_json::{json, Value};
use std::{
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

struct Daemon {
    child: Child,
    base: String,
    client: reqwest::Client,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    /// Start in a home of its own, with `text` as `ocean.toml`.
    async fn start(root: &Path, text: &str) -> Self {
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

    async fn health(&self) -> Value {
        let response = self.client.get(format!("{}/health", self.base)).send();
        response.await.unwrap().json().await.unwrap()
    }

    async fn prompt(&self, cwd: &Path) -> Value {
        let request = self
            .client
            .post(format!("{}/v1/prompt", self.base))
            .json(&json!({"prompt": "hello", "cwd": cwd}));
        request.send().await.unwrap().json().await.unwrap()
    }
}

#[tokio::test]
async fn a_mistake_in_the_settings_is_shown_and_only_a_missing_policy_stops_turns() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let guarded = "[delete_guard]\nprotect = [\"~/keep\"]\n";
    let daemon = Daemon::start(
        root,
        &format!("{guarded}[provider_round_timeout_secs]\nglm = 0\n"),
    )
    .await;
    let health = daemon.health().await;
    assert_eq!(
        health["settings_problems"],
        json!([{
            "section": "provider_round_timeout_secs",
            "line": 4,
            "reason": "wrong value, expected a whole number above 0",
            "refuses_turns": false,
        }])
    );
    let turn = daemon.prompt(root).await;
    assert_eq!(turn["ok"], true, "{turn}");
    drop(daemon);

    let rule = "[[hooks.Stop]]\ncommand = \"check\"\non_failure = \"block\"\n";
    let daemon = Daemon::start(root, &format!("{guarded}{rule}broken =\n")).await;
    let health = daemon.health().await;
    let problem = &health["settings_problems"][0];
    assert_eq!(problem["section"], "ocean.toml");
    assert_eq!(problem["line"], 6);
    assert_eq!(problem["refuses_turns"], true);
    // The copy that the first daemon kept.
    let reason = problem["reason"].as_str().unwrap();
    assert!(reason.contains("last good copy"), "{reason}");
    #[cfg(unix)]
    {
        let guard = health["delete_guard"]["reason"].as_str().unwrap();
        assert!(guard.contains("ocean.toml, line 6"), "{guard}");
    }
    let turn = daemon.prompt(root).await;
    assert_eq!(turn["ok"], false);
    assert_eq!(turn["stop_reason"], "policy_hook_broken");
    drop(daemon);

    let daemon = Daemon::start(root, guarded).await;
    assert_eq!(daemon.health().await["settings_problems"], json!([]));
    assert_eq!(daemon.prompt(root).await["ok"], true);
}
