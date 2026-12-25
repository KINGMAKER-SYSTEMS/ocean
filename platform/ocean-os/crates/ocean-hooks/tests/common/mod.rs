//! Hooks that run a line of shell, and what they are told.

// Each test file compiles this and uses a part of it.
#![allow(dead_code)]

use std::path::Path;

use ocean_core::SessionKind;
use ocean_hooks::{
    payload::{About, News, Payload, ToolUse},
    HookCommand,
};
use serde_json::Value;

pub fn payload(news: News, cwd: &Path) -> Payload {
    let about = About {
        cwd: cwd.display().to_string(),
        session_id: "session".into(),
        session_title: "Fix the build".into(),
        turn_id: "turn".into(),
        client_type: Some("tui".into()),
        kind: SessionKind::Chat,
        agent: None,
        model: "model".into(),
        permission_mode: None,
    };
    Payload::new(news, about)
}

pub fn bash(input: Value) -> ToolUse {
    ToolUse {
        tool_name: "Bash".into(),
        tool_input: input,
        tool_use_id: "call".into(),
        own_name: "bash".into(),
    }
}

pub fn shell(script: &str) -> HookCommand {
    HookCommand {
        args: vec!["-c".into(), script.into()],
        ..HookCommand::new("/bin/sh")
    }
}

/// Whether the process is there. One that is only waiting to be reaped is not.
pub fn runs(pid: &str) -> bool {
    let state = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .unwrap();
    let state = String::from_utf8_lossy(&state.stdout);
    !matches!(state.trim().chars().next(), None | Some('Z'))
}

/// Wait until the process whose id is in `file` has ended.
pub async fn ends(file: &Path) {
    let pid = std::fs::read_to_string(file).unwrap();
    for _ in 0..200 {
        if !runs(pid.trim()) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the process of {} still runs", file.display());
}
