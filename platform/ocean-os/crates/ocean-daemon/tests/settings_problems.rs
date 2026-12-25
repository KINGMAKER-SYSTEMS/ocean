//! What the real daemon does with mistakes in `ocean.toml`.

mod fixture_daemon;

use fixture_daemon::{fixture_root, start_with_settings};
use serde_json::json;

#[tokio::test]
async fn a_mistake_in_the_settings_is_shown_and_only_a_missing_policy_stops_turns() {
    let home = tempfile::tempdir().unwrap();
    let root = &fixture_root(&home);
    let guarded = "[delete_guard]\nprotect = [\"~/keep\"]\n";
    let daemon = start_with_settings(
        root,
        &format!("{guarded}[provider_round_timeout_secs]\nglm = 0\n"),
    )
    .await;
    let health = daemon.get("/health").await.unwrap();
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
    let daemon = start_with_settings(root, &format!("{guarded}{rule}broken =\n")).await;
    let health = daemon.get("/health").await.unwrap();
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

    let daemon = start_with_settings(root, guarded).await;
    let health = daemon.get("/health").await.unwrap();
    assert_eq!(health["settings_problems"], json!([]));
    assert_eq!(daemon.prompt(root).await["ok"], true);
}
