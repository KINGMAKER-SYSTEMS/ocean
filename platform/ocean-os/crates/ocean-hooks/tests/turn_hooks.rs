//! What `TurnEnd` and `Notification` hooks are told, and what they may do.
#![cfg(unix)]

use ocean_core::SessionKind;
use ocean_hooks::{
    turn::{tell, News, Outcome, TurnPayload, Waiting},
    HookCommand, HooksConfig, PAYLOAD_VERSION,
};
use serde_json::json;
use std::{
    path::Path,
    time::{Duration, Instant},
};

fn payload(news: News, cwd: &Path) -> TurnPayload {
    TurnPayload {
        version: PAYLOAD_VERSION,
        news,
        cwd: cwd.display().to_string(),
        session_id: "session".into(),
        session_title: "Fix the build".into(),
        turn_id: "turn".into(),
        client_type: Some("tui".into()),
        kind: SessionKind::Chat,
        agent: None,
        model: "model".into(),
        duration_ms: 90_000,
    }
}

fn ended(outcome: Outcome, cwd: &Path) -> TurnPayload {
    payload(News::TurnEnd { outcome }, cwd)
}

fn shell(script: &str) -> HookCommand {
    HookCommand {
        args: vec!["-c".into(), script.into()],
        ..HookCommand::new("/bin/sh")
    }
}

fn on_turn_end(hooks: Vec<HookCommand>) -> HooksConfig {
    HooksConfig {
        turn_end: hooks,
        ..HooksConfig::default()
    }
}

/// Whether the process is there. One that is only waiting to be reaped is not.
fn runs(pid: &str) -> bool {
    let state = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .unwrap();
    let state = String::from_utf8_lossy(&state.stdout);
    !matches!(state.trim().chars().next(), None | Some('Z'))
}

#[tokio::test]
async fn a_hook_reads_the_event_and_its_own_fields() {
    let dir = tempfile::tempdir().unwrap();
    let config = HooksConfig {
        turn_end: vec![shell("cat > end.json")],
        notification: vec![shell("cat > waiting.json")],
        ..HooksConfig::default()
    };
    let end = ended(Outcome::MaxTurns, dir.path());
    let waiting = payload(
        News::Notification {
            notification_type: Waiting::PermissionPrompt,
        },
        dir.path(),
    );
    for payload in [&end, &waiting] {
        assert_eq!(tell(&config, payload).await, Vec::<String>::new());
    }

    let read = |name: &str| std::fs::read(dir.path().join(name)).unwrap();
    let written: serde_json::Value = serde_json::from_slice(&read("end.json")).unwrap();
    assert_eq!(
        written,
        json!({
            "version": 1,
            "hook_event_name": "TurnEnd",
            "outcome": "max_turns",
            "cwd": dir.path(),
            "session_id": "session",
            "session_title": "Fix the build",
            "turn_id": "turn",
            "client_type": "tui",
            "kind": "chat",
            "model": "model",
            "duration_ms": 90_000,
        })
    );
    for (name, payload) in [("end.json", end), ("waiting.json", waiting)] {
        let back: TurnPayload = serde_json::from_slice(&read(name)).unwrap();
        assert_eq!(back, payload);
    }
}

#[test]
fn a_filter_uses_the_names_of_the_payload() {
    for outcome in Outcome::ALL {
        assert_eq!(json!(outcome), outcome.as_str());
    }
    for waiting in Waiting::ALL {
        assert_eq!(json!(waiting), waiting.as_str());
    }
}

#[tokio::test]
async fn filters_choose_outcome_kind_and_length() {
    let dir = tempfile::tempdir().unwrap();
    let hook = |name: &str| shell(&format!("touch {name}"));
    let config = on_turn_end(vec![
        hook("all"),
        HookCommand {
            matches: vec!["failed".into(), "repeat".into()],
            ..hook("outcome")
        },
        HookCommand {
            matches: vec!["completed".into()],
            ..hook("other-outcome")
        },
        HookCommand {
            kinds: vec![SessionKind::Foreman, SessionKind::Chat],
            min_secs: 90,
            ..hook("chat")
        },
        HookCommand {
            kinds: vec![SessionKind::Factory],
            ..hook("other-kind")
        },
        HookCommand {
            min_secs: 91,
            ..hook("longer")
        },
        HookCommand {
            enabled: false,
            ..hook("off")
        },
    ]);
    let warnings = tell(&config, &ended(Outcome::Failed, dir.path())).await;
    assert_eq!(warnings, Vec::<String>::new());
    let mut ran: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    ran.sort();
    assert_eq!(ran, ["all", "chat", "outcome"]);
}

#[tokio::test]
async fn an_interrupted_turn_is_long_enough_for_any_hook() {
    let dir = tempfile::tempdir().unwrap();
    let config = on_turn_end(vec![HookCommand {
        min_secs: 60,
        ..shell("cat >> told")
    }]);
    for outcome in Outcome::ALL {
        let mut end = ended(outcome, dir.path());
        end.duration_ms = 0;
        assert_eq!(tell(&config, &end).await, Vec::<String>::new());
    }
    let told = std::fs::read(dir.path().join("told")).unwrap();
    // Two payloads in a row would not parse.
    let told: serde_json::Value = serde_json::from_slice(&told).unwrap();
    assert_eq!(told["outcome"], "interrupted");
}

#[tokio::test]
async fn hooks_run_side_by_side_and_one_failure_stays_alone() {
    let dir = tempfile::tempdir().unwrap();
    // Each waits for the other, so one after the other would never end.
    let meet = |mine: &str, other: &str| HookCommand {
        timeout_secs: 20,
        ..shell(&format!(
            "touch {mine}; until [ -e {other} ]; do sleep 0.05; done"
        ))
    };
    let config = on_turn_end(vec![
        meet("a", "b"),
        shell("echo no >&2; exit 3"),
        meet("b", "a"),
        HookCommand::new("/nowhere/at/all"),
    ]);
    let warnings = tell(&config, &ended(Outcome::Completed, dir.path())).await;
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[0].contains("status") && warnings[0].contains("no"));
    assert!(warnings[1].contains("/nowhere/at/all"));
}

#[tokio::test]
async fn a_program_that_a_hook_leaves_behind_is_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let started = Instant::now();
    // The second ends by its time limit, the first on its own.
    let config = on_turn_end(vec![
        shell("sleep 60 & echo $! > left"),
        HookCommand {
            timeout_secs: 1,
            ..shell("sleep 60 & echo $! > late; wait")
        },
    ]);
    let warnings = tell(&config, &ended(Outcome::Completed, dir.path())).await;
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("timed out after 1s"), "{warnings:?}");
    for name in ["left", "late"] {
        let pid = std::fs::read_to_string(dir.path().join(name)).unwrap();
        let mut waited = 0;
        while runs(pid.trim()) {
            assert!(waited < 100, "{name} still runs");
            waited += 1;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[tokio::test]
async fn only_named_variables_reach_a_hook() {
    const SECRET: &str = "OCEAN_HOOKS_TEST_SECRET";
    const NAMED: &str = "OCEAN_HOOKS_TEST_NAMED";
    std::env::set_var(SECRET, "canary");
    std::env::set_var(NAMED, "wanted");
    let dir = tempfile::tempdir().unwrap();
    let config = on_turn_end(vec![HookCommand {
        env: vec![NAMED.into()],
        ..shell("env > env")
    }]);
    tell(&config, &ended(Outcome::Completed, dir.path())).await;
    let env = std::fs::read_to_string(dir.path().join("env")).unwrap();
    assert!(!env.contains("canary"), "a secret reached the hook");
    assert!(env.contains("OCEAN_HOOKS_TEST_NAMED=wanted"));
    assert!(env.lines().any(|line| line.starts_with("PATH=")));
}

#[tokio::test]
async fn a_hook_need_not_read_and_the_folder_may_be_gone() {
    let dir = tempfile::tempdir().unwrap();
    let mark = dir.path().join("mark");
    let config = on_turn_end(vec![HookCommand {
        args: vec![mark.display().to_string()],
        ..HookCommand::new("touch")
    }]);
    let mut payload = ended(Outcome::Completed, &dir.path().join("removed"));
    payload.session_title = "x".repeat(1024 * 1024);
    assert_eq!(tell(&config, &payload).await, Vec::<String>::new());
    assert!(mark.exists());
}
