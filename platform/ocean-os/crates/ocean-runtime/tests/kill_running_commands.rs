//! Alone in its file, because no command starts in its process afterwards.
#![cfg(unix)]

use std::{os::unix::fs::PermissionsExt, path::Path, time::Duration};

use ocean_runtime::{tools::bash::BashTool, types::AgentTool, undo::UndoStore, ToolProgress};
use ocean_spawn::kill_running_commands;
use serde_json::json;

/// The process id that a command has written to `file`.
async fn pid_in(file: &Path) -> i32 {
    loop {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        match text.strip_suffix('\n') {
            Some(pid) => return pid.parse().unwrap(),
            None => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    }
}

fn runs(pid: i32) -> bool {
    // SAFETY: signal 0 is only a question.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Puts a `git` first that writes its process id to `folder` and takes a minute.
fn use_a_slow_git(folder: &Path) {
    let programs = folder.join("programs");
    std::fs::create_dir(&programs).unwrap();
    let git = programs.join("git");
    let pid = folder.join("git").display().to_string();
    let script = format!("#!/bin/sh\necho $$ > '{pid}'\nexec sleep 60\n");
    std::fs::write(&git, script).unwrap();
    std::fs::set_permissions(&git, PermissionsExt::from_mode(0o700)).unwrap();
    let path = std::env::var("PATH").unwrap();
    std::env::set_var("PATH", format!("{}:{path}", programs.display()));
}

/// Turns go on while the process ends, each with one command after the other.
#[tokio::test(flavor = "multi_thread")]
async fn a_process_that_ends_takes_its_commands_along_and_starts_no_more() {
    let folder = tempfile::tempdir().unwrap();
    use_a_slow_git(folder.path());
    let run = |command: String| {
        let tool = BashTool::for_cwd(folder.path().to_owned());
        let command = json!({ "command": command });
        // This is what the agent loop calls.
        let progress = ToolProgress::default();
        async move { tool.execute_reporting("", command, progress).await }
    };
    run("sleep 60 > /dev/null 2>&1 & echo $! > server".into())
        .await
        .unwrap();
    let mut turns = Vec::new();
    for turn in 0..6 {
        let first = run(format!(
            "(sleep 60; touch late) & echo $! > child-{turn}; echo $$ > shell-{turn}; wait; touch late"
        ));
        let second = run("touch late; sleep 60".into());
        turns.push(tokio::spawn(async move { (first.await, second.await) }));
    }
    // These start commands all the time, also at the moment of the kill.
    for turn in 0..6 {
        let quick = BashTool::for_cwd(folder.path().to_owned());
        turns.push(tokio::spawn(async move {
            loop {
                let command = json!({ "command": format!("echo $$ > quick-{turn}; sleep 0.01") });
                let _ = quick.execute("", command).await;
            }
        }));
    }
    let mut waited_for = Vec::new();
    for turn in 0..6 {
        for name in ["shell", "child"] {
            waited_for.push(pid_in(&folder.path().join(format!("{name}-{turn}"))).await);
        }
        pid_in(&folder.path().join(format!("quick-{turn}"))).await;
    }
    let server = pid_in(&folder.path().join("server")).await;
    // What `/rewind` needs is copied before a step, and that Git is at work.
    let project = folder.path().to_owned();
    let store = UndoStore::open(&project.join("undo"), &project, &[]).unwrap();
    let copy = tokio::spawn(async move { store.snapshot(&project).await });
    waited_for.push(pid_in(&folder.path().join("git")).await);

    kill_running_commands();

    let quick = |turn| std::fs::read(folder.path().join(format!("quick-{turn}"))).unwrap();
    let last: Vec<_> = (0..6).map(quick).collect();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(last, (0..6).map(quick).collect::<Vec<_>>());
    assert!(!folder.path().join("late").exists());
    assert!(turns.iter().all(|turn| !turn.is_finished()));
    assert!(!copy.is_finished(), "the step would come next");
    assert!(waited_for.into_iter().all(|pid| !runs(pid)));
    assert!(runs(server), "what runs in the background goes on");
    // SAFETY: the test has started this process.
    unsafe { libc::kill(server, libc::SIGKILL) };
}
