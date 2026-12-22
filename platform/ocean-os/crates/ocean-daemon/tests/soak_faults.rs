//! Soak harness core tests (#2218): real `ocean-daemon` + loopback model stub,
//! one injected fault at a time, silent-stall detection.
//!
//! Short defaults (120s, a fault every 30s) take about two minutes; raise
//! `OCEAN_SOAK_SECS` / `OCEAN_SOAK_INTERVAL_SECS` for long runs.

mod soak;

use std::collections::HashSet;
use std::time::Duration;

use soak::*;

/// Deliberately broken fault: the model stub accepts the next request and never
/// answers, so the session freezes and emits nothing.
struct FreezeFault;

#[async_trait::async_trait(?Send)]
impl Fault for FreezeFault {
    fn kind(&self) -> FaultKind {
        FaultKind::ModelReload
    }
    async fn inject(&self, env: &FaultEnv<'_>) {
        env.stub.set(StubMode::Freeze);
    }
}

/// The model stub returns a clear provider error.
struct ErrorFault;

#[async_trait::async_trait(?Send)]
impl Fault for ErrorFault {
    fn kind(&self) -> FaultKind {
        FaultKind::NetworkLoss
    }
    async fn inject(&self, env: &FaultEnv<'_>) {
        env.stub.set(StubMode::Error);
    }
}

fn one_fault_schedule() -> Schedule {
    // Offsets 1 only: duration 2, interval 1.
    Schedule::new(7, 2, 1)
}

async fn run_one(fault: fn() -> Box<dyn Fault>, deadline: Duration) -> SoakReport {
    let mut harness = Harness::start().await;
    let report = harness
        .run(
            &one_fault_schedule(),
            Pacing::Instant,
            deadline,
            &move |_| fault(),
        )
        .await;
    let path = harness.write_report(&report);
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("read report")).unwrap();
    assert_eq!(
        written["faults"].as_array().unwrap().len(),
        report.faults.len()
    );
    report
}

#[tokio::test]
async fn soak_default_schedule_has_zero_silent_stalls() {
    let schedule = Schedule::from_env();
    let mut harness = Harness::start().await;
    let report = harness
        .run(
            &schedule,
            Pacing::Real,
            DEFAULT_DEADLINE,
            &|kind| match kind {
                FaultKind::Restart => Box::new(RestartFault { twice: false }),
                FaultKind::NetworkLoss => Box::new(NetworkLossFault { outage: None }),
                _ => Box::new(NoopFault(kind)),
            },
        )
        .await;
    let path = harness.write_report(&report);
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("read report")).unwrap();
    assert_eq!(
        written["faults"].as_array().unwrap().len(),
        schedule.plan().len()
    );
    assert!(
        report.faults.iter().all(|f| match f.kind {
            // A cut link ends the in-flight turn with a visible failure.
            FaultKind::NetworkLoss => f.outcome == FaultOutcome::Escalated,
            _ => f.outcome == FaultOutcome::Resumed,
        }),
        "faults must resume, or escalate where the link is cut: {report:?}"
    );
    report.assert_no_silent_stall();
}

#[tokio::test]
async fn frozen_session_is_classified_silent_stall() {
    let report = run_one(|| Box::new(FreezeFault), Duration::from_secs(6)).await;
    assert_eq!(report.faults.len(), 1);
    assert_eq!(
        report.faults[0].outcome,
        FaultOutcome::SilentStall,
        "{:?}",
        report.faults[0]
    );
    assert_eq!(report.count(FaultOutcome::SilentStall), 1);
}

#[tokio::test]
#[should_panic(expected = "SilentStall after injected fault")]
async fn frozen_session_fails_the_soak_assertion() {
    let report = run_one(|| Box::new(FreezeFault), Duration::from_secs(6)).await;
    report.assert_no_silent_stall();
}

#[tokio::test]
async fn clear_provider_error_is_escalated_and_passes() {
    let report = run_one(|| Box::new(ErrorFault), DEFAULT_DEADLINE).await;
    assert_eq!(report.faults.len(), 1);
    let record = &report.faults[0];
    assert_eq!(record.outcome, FaultOutcome::Escalated, "{record:?}");
    assert!(!record.detail.is_empty());
    assert!(!record.detail.starts_with("baseline"), "{record:?}");
    report.assert_no_silent_stall();
}

#[test]
fn schedule_is_seeded_and_injects_one_fault_per_distinct_offset() {
    let a = Schedule::new(42, 120, 30).plan();
    assert_eq!(a, Schedule::new(42, 120, 30).plan());
    assert_eq!(
        a.iter().map(|p| p.offset_secs).collect::<Vec<_>>(),
        vec![30, 60, 90]
    );
    assert_ne!(
        Schedule::new(1, 4000, 10).plan(),
        Schedule::new(2, 4000, 10).plan()
    );
    assert!(Schedule::new(1, 10, 30).plan().is_empty());
}

#[test]
fn classifier_flags_divergent_or_duplicated_transcripts() {
    let frame = |id: &str, data: serde_json::Value| Frame {
        id: id.into(),
        event: data["type"].as_str().unwrap().into(),
        data,
    };
    let expect = Expect {
        turn_id: "t1".into(),
        text: "reply:soak-turn-1".into(),
    };
    let delta = |id: &str, text: &str| {
        frame(
            id,
            serde_json::json!({"type": "assistant_text_delta", "turn_id": "t1", "delta": text}),
        )
    };
    let done = frame(
        "3",
        serde_json::json!({"type": "turn_finished", "turn_id": "t1", "status": "completed"}),
    );
    let good = vec![
        delta("1", "reply:"),
        delta("2", "soak-turn-1"),
        done.clone(),
    ];
    assert_eq!(
        classify(&good, &expect, &HashSet::new()).outcome,
        FaultOutcome::Resumed
    );
    // Replaying a frame already delivered before the fault is a duplicate.
    let seen: HashSet<String> = ["1".to_string()].into();
    assert_eq!(
        classify(&good, &expect, &seen).outcome,
        FaultOutcome::SilentStall
    );
    // Lost text.
    let lost = vec![delta("2", "soak-turn-1"), done];
    assert_eq!(
        classify(&lost, &expect, &HashSet::new()).outcome,
        FaultOutcome::SilentStall
    );
    // Failed turn with a reason is an alert; without one it is silent.
    let failed = |extra: serde_json::Value| {
        let mut data =
            serde_json::json!({"type": "turn_finished", "turn_id": "t1", "status": "failed"});
        data.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        vec![frame("9", data)]
    };
    let alert = failed(serde_json::json!({"error": "provider returned an error"}));
    assert_eq!(
        classify(&alert, &expect, &HashSet::new()).outcome,
        FaultOutcome::Escalated
    );
    let silent = failed(serde_json::json!({"error": "  "}));
    assert_eq!(
        classify(&silent, &expect, &HashSet::new()).outcome,
        FaultOutcome::SilentStall
    );
    assert_eq!(
        classify(&[], &expect, &HashSet::new()).outcome,
        FaultOutcome::SilentStall
    );
}

#[tokio::test]
async fn restart_mid_turn_continues_the_interrupted_turn_once() {
    let report = run_one(|| Box::new(RestartFault { twice: false }), DEFAULT_DEADLINE).await;
    let record = &report.faults[0];
    assert_eq!(record.kind, FaultKind::Restart);
    assert_eq!(record.outcome, FaultOutcome::Resumed, "{record:?}");
    assert_eq!(record.detail, "interrupted turn continued once");
    report.assert_no_silent_stall();
}

#[tokio::test]
async fn restart_during_the_continuation_escalates_with_the_interrupted_outcome() {
    let report = run_one(
        || Box::new(RestartFault { twice: true }),
        Duration::from_secs(8),
    )
    .await;
    let record = &report.faults[0];
    assert_eq!(record.outcome, FaultOutcome::Escalated, "{record:?}");
    assert!(record.detail.contains("daemon_restarted"), "{record:?}");
    assert!(
        record.detail.contains("next turn after recovery completed"),
        "{record:?}"
    );
    report.assert_no_silent_stall();
}

#[tokio::test]
async fn restart_kill_targets_the_daemon_pid_and_respawns_on_the_same_port() {
    let harness = Harness::start().await;
    let env = harness.fault_env();
    let (pid, generation) = (env.daemon.pid(), env.daemon.generation());
    env.daemon.kill();
    env.daemon.respawn().await;
    assert_ne!(env.daemon.pid(), pid);
    assert_eq!(env.daemon.generation(), generation + 1);
}

#[test]
fn restart_classifier_accepts_one_continuation_and_flags_a_second() {
    let frame = |id: &str, data: serde_json::Value| Frame {
        id: id.into(),
        event: data["type"].as_str().unwrap().into(),
        data,
    };
    let expect = Expect {
        turn_id: "t1".into(),
        text: "reply:soak-turn-2".into(),
    };
    let continued = |id: &str, turn: &str| {
        frame(
            id,
            serde_json::json!({
                "type": "extension",
                "extension": "ocean.turn_continued",
                "payload": {"turn_id": turn, "interrupted_request_id": "t1"},
            }),
        )
    };
    let reply = |id: &str, turn: &str, delta: &str| {
        frame(
            id,
            serde_json::json!({"type": "assistant_text_delta", "turn_id": turn, "delta": delta}),
        )
    };
    let done = frame(
        "9",
        serde_json::json!({"type": "turn_finished", "turn_id": "t2", "status": "completed"}),
    );
    let good = vec![
        continued("1", "t2"),
        reply("2", "t2", "reply:soak-turn-2"),
        done.clone(),
    ];
    assert!(is_terminal(&good, "t1"));
    let verdict = classify(&good, &expect, &HashSet::new());
    assert_eq!(verdict.outcome, FaultOutcome::Resumed, "{verdict:?}");
    // No continuation yet: the original turn id never finishes.
    assert!(!is_terminal(&good[1..2], "t1"));
    let twice = vec![continued("1", "t2"), continued("3", "t3"), done];
    assert_eq!(
        classify(&twice, &expect, &HashSet::new()).outcome,
        FaultOutcome::SilentStall
    );
}

#[tokio::test]
async fn network_loss_between_turns_resumes_on_the_next_turn() {
    let report = run_one(
        || {
            Box::new(NetworkLossFault {
                outage: Some(Duration::from_secs(2)),
            })
        },
        DEFAULT_DEADLINE,
    )
    .await;
    let record = &report.faults[0];
    assert_eq!(record.outcome, FaultOutcome::Resumed, "{record:?}");
    report.assert_no_silent_stall();
}

#[tokio::test]
async fn network_loss_mid_turn_escalates_with_a_provider_failure() {
    let report = run_one(
        || Box::new(NetworkLossFault { outage: None }),
        DEFAULT_DEADLINE,
    )
    .await;
    let record = &report.faults[0];
    assert_eq!(record.outcome, FaultOutcome::Escalated, "{record:?}");
    assert!(
        record.detail.contains("next turn after recovery completed"),
        "{record:?}"
    );
    report.assert_no_silent_stall();
}
