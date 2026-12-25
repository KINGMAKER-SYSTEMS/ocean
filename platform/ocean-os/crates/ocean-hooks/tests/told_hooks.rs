//! The hooks that nobody waits for: what they are told, and how each program runs.
#![cfg(unix)]

mod common;

use common::{ends, payload, shell};
use ocean_core::SessionKind;
use ocean_hooks::{
    payload::{News, Outcome, Payload, Waiting},
    run, HookCommand, HookEvent, HooksConfig,
};
use serde_json::json;
use std::{
    path::Path,
    time::{Duration, Instant},
};

fn ended(outcome: Outcome, cwd: &Path) -> Payload {
    let duration_ms = 90_000;
    payload(
        News::TurnEnd {
            outcome,
            duration_ms,
        },
        cwd,
    )
}

fn on_turn_end(hooks: Vec<HookCommand>) -> HooksConfig {
    [(HookEvent::TurnEnd, hooks)].into()
}

/// Run the hooks and return what went wrong.
async fn tell(config: &HooksConfig, payload: &Payload) -> Vec<String> {
    let verdict = run(config, payload).await;
    // Nobody waits for these hooks, so there is nothing that they could change.
    assert_eq!((verdict.block, verdict.ask), (None, None));
    assert_eq!(verdict.context, Vec::<String>::new());
    verdict.reports
}

#[tokio::test]
async fn a_hook_reads_the_event_and_its_own_fields() {
    let dir = tempfile::tempdir().unwrap();
    let config = HooksConfig::from([
        (HookEvent::TurnEnd, vec![shell("cat > end.json")]),
        (HookEvent::Notification, vec![shell("cat > waiting.json")]),
    ]);
    let end = ended(Outcome::MaxTurns, dir.path());
    let waiting = payload(
        News::Notification {
            notification_type: Waiting::PermissionPrompt,
            duration_ms: 1,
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
        let back: Payload = serde_json::from_slice(&read(name)).unwrap();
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
            projects: vec![dir.path().display().to_string()],
            ..hook("project")
        },
        HookCommand {
            projects: vec![dir.path().join("app").display().to_string()],
            ..hook("other-project")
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
    assert_eq!(ran, ["all", "chat", "outcome", "project"]);
}

#[tokio::test]
async fn an_interrupted_turn_is_long_enough_for_any_hook() {
    let dir = tempfile::tempdir().unwrap();
    let config = on_turn_end(vec![HookCommand {
        min_secs: 60,
        ..shell("cat >> told")
    }]);
    for &outcome in Outcome::ALL {
        let news = News::TurnEnd {
            outcome,
            duration_ms: 0,
        };
        let end = payload(news, dir.path());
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
        // Exit code 2 stops nothing here, and neither does the output.
        shell("echo '{\"decision\": \"block\"}'; echo no >&2; exit 2"),
        meet("b", "a"),
        HookCommand::new("/nowhere/at/all"),
    ]);
    let warnings = tell(&config, &ended(Outcome::Completed, dir.path())).await;
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[0].contains("status") && warnings[0].contains("no"));
    assert!(warnings[1].starts_with("hook `TurnEnd#4` failed: it did not start: "));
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
        ends(&dir.path().join(name)).await;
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
    payload.about.session_title = "x".repeat(1024 * 1024);
    assert_eq!(tell(&config, &payload).await, Vec::<String>::new());
    assert!(mark.exists());
}
