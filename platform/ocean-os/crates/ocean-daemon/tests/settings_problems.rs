//! What the real daemon does with mistakes in `ocean.toml`.
use real_daemon::Daemon;
use serde_json::{json, Value};

mod real_daemon;

async fn health_of(daemon: &Daemon) -> Value {
    let response = daemon.client.get(format!("{}/health", daemon.base)).send();
    response.await.unwrap().json().await.unwrap()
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
    let health = health_of(&daemon).await;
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
    let health = health_of(&daemon).await;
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
    assert_eq!(health_of(&daemon).await["settings_problems"], json!([]));
    assert_eq!(daemon.prompt(root).await["ok"], true);
}
