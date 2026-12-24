//! Alone in its file, because it kills every command of its process.
#![cfg(unix)]

use std::{path::Path, time::Duration};

use ocean_runtime::{
    tools::bash::{kill_running_commands, BashTool},
    types::AgentTool,
};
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

#[tokio::test]
async fn only_what_a_turn_waits_for_is_killed() {
    let folder = tempfile::tempdir().unwrap();
    let run = |id: &'static str, command: &'static str| {
        let tool = BashTool::for_cwd(folder.path().to_owned());
        async move { tool.execute(id, json!({ "command": command })).await }
    };
    run("server", "sleep 60 > /dev/null 2>&1 & echo $! > server")
        .await
        .unwrap();
    let waiting = tokio::spawn(run(
        "waiting",
        "(sleep 60; touch late) & echo $! > child; echo $$ > shell; wait; touch late",
    ));
    let server = pid_in(&folder.path().join("server")).await;
    let shell = pid_in(&folder.path().join("shell")).await;
    let child = pid_in(&folder.path().join("child")).await;

    kill_running_commands();

    // The tool sees the end of its command, which also reaps the shell.
    let ended = tokio::time::timeout(Duration::from_secs(20), waiting).await;
    ended.expect("the command has ended").unwrap().unwrap();
    assert!(!runs(shell) && !runs(child));
    assert!(!folder.path().join("late").exists());
    assert!(runs(server), "what runs in the background goes on");
    // SAFETY: the test has started this process.
    unsafe { libc::kill(server, libc::SIGKILL) };
}
