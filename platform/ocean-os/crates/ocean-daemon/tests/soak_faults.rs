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

impl Fault for FreezeFault {
    fn kind(&self) -> FaultKind {
        FaultKind::ModelReload
    }
    fn inject(&self, env: &FaultEnv<'_>) {
        env.stub.set(StubMode::Freeze);
    }
}

/// The model stub returns a clear provider error.
struct ErrorFault;

impl Fault for ErrorFault {
    fn kind(&self) -> FaultKind {
        FaultKind::NetworkLoss
    }
    fn inject(&self, env: &FaultEnv<'_>) {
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
        .run(&schedule, Pacing::Real, DEFAULT_DEADLINE, &|kind| {
            Box::new(NoopFault(kind))
        })
        .await;
    let path = harness.write_report(&report);
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("read report")).unwrap();
    assert_eq!(
        written["faults"].as_array().unwrap().len(),
        schedule.plan().len()
    );
    assert!(
        report
            .faults
            .iter()
            .all(|f| f.outcome == FaultOutcome::Resumed),
        "no-op faults must resume: {report:?}"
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
