//! Alone in its file, because no program starts in its process afterwards.
#![cfg(unix)]

mod common;

use std::time::Duration;

use common::{bash, ends, payload, shell};
use ocean_hooks::{
    payload::{News, Outcome},
    run, HookCommand, HookEvent, HooksConfig, OnFailure,
};
use serde_json::json;

#[tokio::test(flavor = "multi_thread")]
async fn a_process_that_ends_takes_its_hooks_along_and_nothing_follows_from_that() {
    let folder = tempfile::tempdir().unwrap();
    let slow = |name: &str| HookCommand {
        on_failure: OnFailure::Continue,
        ..shell(&format!("sleep 60 & echo $! > {name}; wait"))
    };
    let config = HooksConfig::from([
        (HookEvent::PreToolUse, vec![slow("before")]),
        (HookEvent::TurnEnd, vec![slow("ended")]),
    ]);
    let before = News::PreToolUse {
        call: bash(json!({"command": "ls"})),
    };
    let ended = News::TurnEnd {
        outcome: Outcome::Completed,
        duration_ms: 1,
    };
    let waiting: Vec<_> = [before, ended]
        .into_iter()
        .map(|news| {
            let (config, payload) = (config.clone(), payload(news, folder.path()));
            tokio::spawn(async move { run(&config, &payload).await })
        })
        .collect();
    let files = ["before", "ended"].map(|name| folder.path().join(name));
    tokio::time::timeout(Duration::from_secs(30), async {
        for file in &files {
            while !std::fs::read_to_string(file).is_ok_and(|text| text.ends_with('\n')) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    })
    .await
    .expect("the hooks start");

    ocean_spawn::kill_running_commands();

    for file in &files {
        ends(file).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    // The tool behind the first hook would run next.
    assert!(waiting.iter().all(|hook| !hook.is_finished()));
}
