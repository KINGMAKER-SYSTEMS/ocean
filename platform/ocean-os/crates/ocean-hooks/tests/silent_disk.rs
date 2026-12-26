//! A hook of a chat whose folder is on a disk that does not answer.
#![cfg(unix)]

mod common;

use common::{bash, payload, shell};
use ocean_hooks::{payload::News, run, HookCommand, HookEvent, HooksConfig, OnFailure};
use ocean_spawn::folder::dead_disk::DeadDisk;
use serde_json::json;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

/// Two folders. The path of the first has a part that no other test uses.
fn folders(part: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let (project, outside) = (root.path().join(part), root.path().join("outside"));
    for folder in [&project, &outside] {
        std::fs::create_dir(folder).unwrap();
    }
    (root, project, outside)
}

fn before_a_tool(hooks: Vec<HookCommand>) -> HooksConfig {
    [(HookEvent::PreToolUse, hooks)].into()
}

fn call() -> News {
    let call = bash(json!({"command": "ls"}));
    News::PreToolUse { call }
}

/// The program runs outside of its folder, and only the first event waits for that.
#[tokio::test]
async fn a_hook_keeps_its_time_limit_while_its_disk_says_nothing() {
    let (_root, project, outside) = folders("hook-dead");
    let _disk = DeadDisk::with("/hook-dead");
    let ran = outside.join("ran");
    let config = before_a_tool(vec![
        shell(&format!("pwd >> {}", ran.display())),
        HookCommand {
            timeout_secs: 1,
            ..shell("sleep 60")
        },
    ]);
    for limit in [30, 8] {
        let begun = Instant::now();
        let verdict = run(&config, &payload(call(), &project)).await;
        let took = begun.elapsed();
        assert!(took < Duration::from_secs(limit), "{took:?}");
        let failed = "hook `PreToolUse#2` failed: it timed out after 1s";
        assert_eq!(verdict.reports, [failed]);
    }
    let ran = std::fs::read_to_string(ran).unwrap();
    assert_eq!(ran.lines().count(), 2);
    assert!(!ran.contains("hook-dead"), "{ran}");
}

/// Its time limit is for the program.
#[tokio::test]
async fn a_hook_waits_for_a_disk_that_wakes_up() {
    let (_root, project, _) = folders("hook-waking");
    let _disk = DeadDisk::slow("/hook-waking", Duration::from_secs(5));
    let config = before_a_tool(vec![HookCommand {
        timeout_secs: 1,
        on_failure: OnFailure::Block,
        ..shell("touch checked")
    }]);
    let verdict = run(&config, &payload(call(), &project)).await;
    assert_eq!((verdict.block, verdict.reports), (None, vec![]));
    assert!(project.join("checked").exists());
}

/// Nobody can tell whether the folder leads to a project of the hook. A hook that has to
/// check something runs then. One for a project on a dead disk keeps out of all others.
#[tokio::test]
async fn the_projects_of_a_hook_can_be_on_a_dead_disk() {
    let (_root, project, outside) = folders("hook-project");
    let _disk = DeadDisk::with("/hook-project");
    let of = |folder: &PathBuf, on_failure| HookCommand {
        projects: vec![folder.display().to_string()],
        on_failure,
        ..HookCommand::new("true")
    };
    for (cwd, expected) in [
        (&project, [true, true, true, false]),
        (&outside, [false, false, true, true]),
    ] {
        let config = before_a_tool(vec![
            of(&project, OnFailure::Block),
            of(&project, OnFailure::Continue),
            of(&outside, OnFailure::Block),
            of(&outside, OnFailure::Continue),
        ]);
        let verdict = run(&config, &payload(call(), cwd)).await;
        let ran: Vec<_> = verdict.runs.iter().map(|run| run.hook.as_str()).collect();
        let names = [
            "PreToolUse#1",
            "PreToolUse#2",
            "PreToolUse#3",
            "PreToolUse#4",
        ];
        let expected = names.iter().zip(expected).filter(|(_, runs)| *runs);
        let expected: Vec<_> = expected.map(|(name, _)| *name).collect();
        assert_eq!(ran, expected, "{}", cwd.display());
    }
}
