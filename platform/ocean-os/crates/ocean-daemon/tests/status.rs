//! `GET /v1/status` of a real daemon.

mod fixture_daemon;

use std::time::Duration;

use fixture_daemon::{fixture_root, start_with_settings};
use serde_json::json;

#[tokio::test]
async fn the_status_says_whether_all_is_right_and_what_takes_up_the_space() {
    let home = tempfile::tempdir().unwrap();
    let root = &fixture_root(&home);
    let settings = "[storage]\nlimit_gb = 3\n[titles]\nautomatic = 1\n";
    let daemon = start_with_settings(root, settings).await;
    daemon.prompt(root).await;

    let status = tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            let status = daemon.get("/v1/status").await.unwrap();
            if !status["storage"].is_null() {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });
    let status = status.await.expect("nobody looked at the disk");
    assert_eq!(status["all_right"], false);
    assert_eq!(status["settings_problems"][0]["section"], "titles");
    let messages = status["messages"].as_array().unwrap();
    let problems = status["problems"].as_array().unwrap();
    assert_eq!(messages.len(), problems.len() + 1);
    let settings = messages.last().unwrap().as_str().unwrap();
    assert!(
        settings.contains("ocean.toml") && settings.contains("titles"),
        "{settings}"
    );
    let health = daemon.get("/health").await.unwrap();
    assert_eq!(status["problems"], health["problems"]);
    assert_eq!(status["rev"], health["rev"]);

    let storage = &status["storage"];
    assert_eq!(storage["limit_bytes"], json!(3_000_000_000_u64));
    assert!(storage["free_bytes"].is_u64(), "{storage}");
    let parts = storage["parts"].as_array().unwrap();
    let chats = parts.iter().find(|part| part["part"] == "chats").unwrap();
    assert!(chats["bytes"].as_u64().unwrap() > 0, "{storage}");
    assert_eq!(chats["limited"], false);
    assert!(chats["deleted_by"].as_str().unwrap().starts_with("you"));
    let limited = parts.iter().filter(|part| part["limited"] == true);
    let limited: u64 = limited.map(|part| part["bytes"].as_u64().unwrap()).sum();
    assert_eq!(storage["limited_bytes"], limited);
    let text = status.to_string();
    assert!(!text.contains(root.to_str().unwrap()), "{text}");
}
