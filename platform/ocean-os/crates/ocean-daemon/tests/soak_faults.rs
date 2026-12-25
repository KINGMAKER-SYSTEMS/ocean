//! Soak harness core tests (#2218): real `ocean-daemon` + loopback model stub,
//! one injected fault at a time, silent-stall detection.
//!
//! The default soak injects every kind of fault once and never waits between
//! them; the `#[ignore]`d `long_soak` spreads the same kind of schedule over 8h
//! or more of real time (`OCEAN_SOAK_SECS` / `OCEAN_SOAK_INTERVAL_SECS`). See
//! `platform/ocean-os/docs/RELIABILITY_SOAK.md`.

mod soak;

/// Minimum duration of a long soak run: 8 hours.
const LONG_SOAK_SECS: u64 = 8 * 60 * 60;

use std::collections::HashSet;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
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
    run_one_on(&mut harness, fault, deadline).await
}

async fn run_one_on(
    harness: &mut Harness,
    fault: fn() -> Box<dyn Fault>,
    deadline: Duration,
) -> SoakReport {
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

/// Real fault for each kind, shared by the short and the long soak.
fn soak_fault(kind: FaultKind) -> Box<dyn Fault> {
    match kind {
        FaultKind::Restart => Box::new(RestartFault { twice: false }),
        FaultKind::NetworkLoss => Box::new(NetworkLossFault { outage: None }),
        FaultKind::ModelReload => Box::new(ModelReloadFault { window: WINDOW }),
        FaultKind::SleepWake => Box::new(SleepWakeFault::new(WINDOW)),
    }
}

/// Run `schedule` against the real daemon with all four faults and assert that
/// every fault resumed (or escalated, for a cut link) and none went silent.
async fn run_soak(schedule: &Schedule, pacing: Pacing) {
    let mut harness = Harness::start().await;
    let report = harness
        .run(schedule, pacing, DEFAULT_DEADLINE, &soak_fault)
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

/// Short mode: the default schedule, one fault of every kind, unless
/// `OCEAN_SOAK_SECS` / `OCEAN_SOAK_INTERVAL_SECS` override it.
#[tokio::test]
async fn soak_default_schedule_has_zero_silent_stalls() {
    run_soak(&Schedule::from_env(), Pacing::Instant).await;
}

/// Long mode (8h or more), run by hand; see platform/ocean-os/docs/RELIABILITY_SOAK.md.
/// Same faults as short mode, in real time; `OCEAN_SOAK_SECS` defaults to 8 hours here.
#[tokio::test]
#[ignore = "long soak: run with OCEAN_SOAK_SECS=28800 and --ignored long_soak"]
async fn long_soak() {
    let mut schedule = Schedule::from_env();
    if std::env::var_os("OCEAN_SOAK_SECS").is_none_or(|v| v.is_empty()) {
        schedule.duration_secs = LONG_SOAK_SECS;
    }
    assert!(
        schedule.duration_secs >= LONG_SOAK_SECS,
        "long_soak needs OCEAN_SOAK_SECS of at least {LONG_SOAK_SECS} (8h), got {}",
        schedule.duration_secs
    );
    run_soak(&schedule, Pacing::Real).await;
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
fn the_default_schedule_injects_every_kind_of_fault() {
    for seed in 0..50 {
        let plan = Schedule::new(seed, DEFAULT_SOAK_SECS, DEFAULT_SOAK_INTERVAL_SECS).plan();
        assert_eq!(plan.len(), FaultKind::ALL.len(), "{plan:?}");
        for kind in FaultKind::ALL {
            assert!(plan.iter().any(|fault| fault.kind == kind), "{plan:?}");
        }
    }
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

/// A turn that finished is answered the same after the daemon was killed and
/// came back, to a caller that reads it and to one that sends it again.
#[tokio::test]
async fn message_id_of_a_finished_turn_is_answered_the_same_after_a_kill() {
    let harness = Harness::start().await;
    let env = harness.fault_env();
    let id = uuid::Uuid::new_v4().to_string();
    let request = serde_json::json!({
        "message_id": id,
        "prompt": "soak-turn-1",
        "cwd": harness.root,
        "client_type": "test",
    });
    let (status, first) = harness.post_turn(&request).await;
    assert_eq!(status, 202, "{first}");
    assert_eq!(first["turn_id"], id.as_str());
    let before = harness.ended_message(&id).await;
    assert_eq!(before["state"], "done", "{before}");
    assert_eq!(before["result"]["text"], "reply:soak-turn-1\n", "{before}");
    assert_eq!(before["session_id"], first["session_id"], "{before}");

    env.daemon.kill();
    env.daemon.respawn().await;
    assert_eq!(harness.get_message(&id).await, (200, before));
    let (status, repeat) = harness.post_turn(&request).await;
    assert_eq!(status, 200, "{repeat}");
    assert_eq!(repeat["repeated"], true, "{repeat}");
    assert_eq!(repeat["status"], "completed", "{repeat}");
    for field in ["message_id", "turn_id", "session_id"] {
        assert_eq!(repeat[field], first[field], "{repeat}");
    }
    assert_eq!(env.stub.hits(), 1, "a repeat must not reach the model");
}

/// A restart cuts a turn off at the model, by a kill or by a shutdown that does
/// not wait for it. Its row gets one more turn with the same settings when its
/// caller asked for that, and none otherwise. A second restart ends it.
#[cfg(unix)]
#[tokio::test]
async fn message_id_of_a_turn_that_is_cut_off_runs_once_more_or_not_at_all() {
    let harness = Harness::start().await;
    let env = harness.fault_env();
    for (on_restart, restarts, turns, state) in [
        ("resume", 1, 2, "done"),
        ("resume", 2, 2, "interrupted"),
        ("stop", 1, 1, "interrupted"),
        ("stop", 2, 1, "interrupted"),
    ] {
        for planned in [false, true] {
            let case = format!("{on_restart}, {restarts} restarts, planned: {planned}");
            let id = uuid::Uuid::new_v4().to_string();
            let request = serde_json::json!({
                "message_id": id,
                "on_restart": on_restart,
                "prompt": "soak-turn-1",
                "model_id": "glm/glm-5.3",
                "thinking_level": "high",
                "cwd": harness.root,
                "client_type": "test",
            });
            env.stub.reset_hits();
            env.stub.set(StubMode::Paused);
            let (status, first) = harness.post_turn(&request).await;
            assert_eq!(status, 202, "{case}: {first}");
            for restart in 1..=restarts {
                env.stub.wait_hits(turns.min(restart)).await;
                if planned {
                    env.daemon.shut_down().await;
                } else {
                    env.daemon.kill();
                }
                if restart == restarts {
                    env.stub.set(StubMode::Normal);
                }
                env.daemon.respawn().await;
            }

            let message = harness.ended_message(&id).await;
            assert_eq!(message["state"], state, "{case}: {message}");
            assert_eq!(message["attempt"], turns, "{case}: {message}");
            assert_eq!(message["session_id"], first["session_id"], "{case}");
            assert_eq!(message["turn_id"] == first["turn_id"], turns == 1, "{case}");
            if state == "done" {
                assert_eq!(message["result"]["text"], "reply:soak-turn-1\n", "{case}");
            } else {
                assert_eq!(message["reason"], "daemon_restarted", "{case}");
            }
            let (status, repeat) = harness.post_turn(&request).await;
            assert_eq!(status, 200, "{case}: {repeat}");
            assert_eq!(repeat["turn_id"], message["turn_id"], "{case}: {repeat}");
            // Give a turn that should not start the time to do so.
            tokio::time::sleep(WINDOW).await;
            assert_eq!(env.stub.hits(), turns, "{case}");
            let request = env.stub.last_request();
            assert_eq!(request["model"], "glm-5.3", "{case}");
            assert_eq!(request["reasoning_effort"], "high", "{case}");
        }
    }
}

/// The terminal, `ocean prompt` and other programs send a turn and wait for it
/// with this code. A restart costs them neither the turn nor its answer.
#[tokio::test]
async fn message_id_of_a_turn_that_a_program_waits_for_gets_its_answer_across_a_restart() {
    use ocean_agent_sdk::{AgentSessionId, AgentTurnId, AgentTurnRequest, OnRestart};
    use ocean_cli::once;

    let harness = Harness::start().await;
    let env = harness.fault_env();
    env.stub.set(StubMode::Paused);
    let id = AgentTurnId::new_v4();
    let request = AgentTurnRequest {
        session_id: Some(AgentSessionId::new_v4()),
        create_if_missing: true,
        message_id: Some(id),
        on_restart: Some(OnRestart::Resume),
        prompt: "soak-turn-1".into(),
        cwd: harness.root.to_string_lossy().into_owned(),
        client_type: Some("cli".into()),
        ..Default::default()
    };
    let (http, base) = (reqwest::Client::new(), harness.base.as_str());
    let first = once::send(&http, base, &request, |_, _| {}).await.unwrap();
    env.stub.wait_hits(1).await;
    let running = once::news(&http, base, id, None).await.unwrap();
    assert!(!running.has_ended(), "{running:?}");

    let program = async {
        let mut message = running;
        while !message.has_ended() {
            let news = once::news(&http, base, id, Some(&message.rev)).await;
            message = news.unwrap();
        }
        message
    };
    let restart = async {
        env.daemon.kill();
        env.stub.set(StubMode::Normal);
        // Long enough for the program to ask a daemon that is not there.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        env.daemon.respawn().await;
        // The answer to the request got lost with the daemon, so it goes again.
        once::send(&http, base, &request, |_, _| {}).await.unwrap()
    };
    let both = async { tokio::join!(program, restart) };
    let both = tokio::time::timeout(Duration::from_secs(60), both).await;
    let (message, repeat) = both.expect("the program got no answer");
    assert_eq!(message.state, "done", "{message:?}");
    assert_eq!(message.result.unwrap().text, "reply:soak-turn-1\n");
    assert!(repeat.repeated);
    assert_eq!(repeat.session_id, first.session_id);
    assert_eq!(env.stub.hits(), 2, "one turn, resumed once");
    let health = env.daemon.health().await;
    assert_eq!(health["legacy_prompt_calls_total"], 0);
}

/// A shutdown stops many turns at once, each somewhere between two answers of
/// the model. Wherever that was, the next daemon resumes every one of them.
#[cfg(unix)]
#[tokio::test]
async fn message_id_of_a_turn_that_is_shut_down_between_model_rounds_is_resumed() {
    let harness = Harness::start().await;
    let env = harness.fault_env();
    env.stub.set(StubMode::Working);
    let ids: Vec<_> = (0..12).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    for (n, id) in ids.iter().enumerate() {
        let request = serde_json::json!({
            "message_id": id,
            "on_restart": "resume",
            "prompt": format!("soak-turn-{n}"),
            "cwd": harness.root,
            "client_type": "test",
        });
        let (status, answer) = harness.post_turn(&request).await;
        assert_eq!(status, 202, "{answer}");
    }
    env.stub.wait_hits(3 * ids.len()).await;
    env.daemon.shut_down().await;
    env.stub.set(StubMode::Normal);
    env.daemon.respawn().await;
    for (n, id) in ids.iter().enumerate() {
        let message = harness.ended_message(id).await;
        assert_eq!(message["state"], "done", "{message}");
        assert_eq!(message["attempt"], 2, "{message}");
        let reply = format!("reply:soak-turn-{n}\n");
        assert_eq!(message["result"]["text"], reply, "{message}");
    }
}

/// Three senders post into a room until the daemon is killed under them. What was
/// answered is there once, at the number that the answer named, and the file is whole.
#[tokio::test]
async fn every_answered_room_post_survives_a_kill_once() {
    let harness = Harness::start().await;
    let env = harness.fault_env();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let send = |path: &str, body: serde_json::Value| {
        let request = client.post(format!("{}/v1/rooms/persistent{path}", harness.base));
        let request = request.timeout(Duration::from_secs(10)).json(&body);
        async move {
            let answer = request.send().await.ok()?;
            let status = answer.status().as_u16();
            Some((status, answer.json::<serde_json::Value>().await.ok()?))
        }
    };
    let (status, room) = send("", serde_json::json!({"key": "floor", "name": "Floor"}))
        .await
        .unwrap();
    assert_eq!(status, 201, "{room}");
    let (status, joined) = send("/floor/participants", serde_json::json!({"kind": "human"}))
        .await
        .unwrap();
    assert_eq!(status, 200, "{joined}");

    let answered = std::cell::RefCell::new(Vec::new());
    let sender = |name: usize| {
        let (send, answered) = (&send, &answered);
        async move {
            for n in 0..1_000 {
                let body = format!("post {name}-{n}");
                let post = serde_json::json!({"body": body});
                // The daemon is gone, perhaps in the middle of its answer.
                let Some((status, answer)) = send("/floor/messages", post).await else {
                    return;
                };
                assert_eq!(status, 201, "{answer}");
                let seq = answer["message"]["seq"].as_u64().expect("the number");
                answered.borrow_mut().push((seq, body));
            }
        }
    };
    let kill = async {
        while answered.borrow().len() < 300 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        env.daemon.kill();
    };
    tokio::time::timeout(Duration::from_secs(120), async {
        tokio::join!(sender(0), sender(1), sender(2), kill)
    })
    .await
    .expect("the posts never ended");
    let mut answered = answered.into_inner();
    answered.sort();
    assert!((300..3_000).contains(&answered.len()), "{}", answered.len());

    env.daemon.respawn().await;
    let mut saved = Vec::new();
    let mut after = String::new();
    loop {
        let page = harness
            .get(&format!(
                "/v1/rooms/persistent/floor/transcript?limit=1000{after}"
            ))
            .await;
        for message in page["transcript"].as_array().expect("messages") {
            let body = message["body"].as_str().unwrap().to_string();
            saved.push((message["seq"].as_u64().unwrap(), body));
        }
        if page["has_more"] != true {
            break;
        }
        after = format!("&after_seq={}", saved.last().unwrap().0);
    }
    let bodies: HashSet<_> = saved.iter().map(|(_, body)| body).collect();
    assert_eq!(bodies.len(), saved.len(), "nothing is there twice");
    for post in &answered {
        assert!(saved.contains(post), "{post:?} was answered and is gone");
    }
    env.daemon.kill();
    let file = rusqlite::Connection::open(harness.root.join("config/rooms.db")).unwrap();
    let whole: String = file
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(whole, "ok");
}

/// The table of messages, as another program of the same user could open it.
fn message_table(harness: &Harness) -> ocean_store::SessionMessageStore {
    ocean_store::SessionMessageStore::open(harness.root.join("config/rooms.db")).unwrap()
}

/// Work for a session, saved the way Ocean saves what it queues itself. No route
/// of the daemon does that.
fn queue_message(
    harness: &Harness,
    session: uuid::Uuid,
    n: usize,
    deadline_ms: Option<i64>,
) -> String {
    let id = uuid::Uuid::new_v4();
    let body = serde_json::json!({
        "config_dir": harness.root.join("config").canonicalize().unwrap(),
        "request": {
            "session_id": session,
            "create_if_missing": true,
            "on_restart": "resume",
            "prompt": format!("soak-turn-{n}"),
            "cwd": harness.root,
            "client_type": "test",
        },
    });
    let message = ocean_store::SessionMessage {
        body: Some(body.to_string()),
        deadline_ms,
        ..ocean_store::SessionMessage::new(id, Some(session), now_ms())
    };
    let queued = message_table(harness).enqueue(&message, 16).unwrap();
    assert_eq!(queued, ocean_store::Enqueued::Saved);
    id.to_string()
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Queued messages survive a kill, also one that comes while the first of them
/// runs. They run in order, each once, and only the one that was cut off is
/// resumed.
#[tokio::test]
async fn message_id_of_a_queued_message_survives_kills_and_runs_in_order() {
    let harness = Harness::start().await;
    let env = harness.fault_env();
    env.daemon.kill();
    let session = uuid::Uuid::new_v4();
    let ids: Vec<_> = (1..=3)
        .map(|n| queue_message(&harness, session, n, None))
        .collect();
    env.stub.set(StubMode::Paused);
    env.daemon.respawn().await;
    env.stub.wait_hits(1).await;
    assert_eq!(harness.get_message(&ids[0]).await.1["state"], "running");
    assert_eq!(harness.get_message(&ids[1]).await.1["state"], "queued");
    env.daemon.kill();
    env.stub.set(StubMode::Normal);
    env.daemon.respawn().await;

    let mut last_end = 0;
    for (n, id) in (1..).zip(&ids) {
        let message = harness.ended_message(id).await;
        assert_eq!(message["state"], "done", "{message}");
        assert_eq!(message["attempt"], if n == 1 { 2 } else { 1 }, "{message}");
        let reply = format!("reply:soak-turn-{n}\n");
        assert_eq!(message["result"]["text"], reply, "{message}");
        assert!(message["started_ms"].as_i64().unwrap() >= last_end);
        last_end = message["finished_ms"].as_i64().unwrap();
    }
    assert_eq!(env.stub.hits(), 4);
}

/// The time of two messages runs out while no daemon runs: of one that waited,
/// and of one that a restart would otherwise resume.
#[tokio::test]
async fn message_id_of_a_message_whose_deadline_passed_while_the_daemon_was_down_fails() {
    let harness = Harness::start().await;
    let env = harness.fault_env();
    env.daemon.kill();
    let deadline = now_ms() + 4_000;
    let session = uuid::Uuid::new_v4();
    let ids = [1, 2].map(|n| queue_message(&harness, session, n, Some(deadline)));
    env.stub.set(StubMode::Paused);
    env.daemon.respawn().await;
    env.stub.wait_hits(1).await;
    env.daemon.kill();
    env.stub.set(StubMode::Normal);
    let left = u64::try_from(deadline - now_ms()).unwrap_or_default();
    tokio::time::sleep(Duration::from_millis(left + 50)).await;
    env.daemon.respawn().await;
    for id in &ids {
        let message = harness.ended_message(id).await;
        assert_eq!(message["state"], "failed", "{message}");
        assert_eq!(message["reason"], "deadline", "{message}");
    }
    tokio::time::sleep(WINDOW).await;
    assert_eq!(env.stub.hits(), 1, "neither goes on");
}

/// Messages are cancelled just as they end. Each gets one of the two ends, for
/// good, and the messages behind them still run.
#[tokio::test]
async fn message_id_of_a_message_that_is_cancelled_as_it_ends_has_one_end() {
    let harness = Harness::start().await;
    let env = harness.fault_env();
    env.daemon.kill();
    let mut pairs = Vec::new();
    for n in 0..12 {
        let session = uuid::Uuid::new_v4();
        let first = queue_message(&harness, session, n, None);
        pairs.push((first, queue_message(&harness, session, 100 + n, None)));
    }
    env.daemon.respawn().await;
    let cancels = pairs.iter().enumerate().map(|(n, (first, _))| {
        let harness = &harness;
        async move {
            tokio::time::sleep(Duration::from_millis(15 * n as u64)).await;
            harness.post(&format!("/v1/messages/{first}/cancel")).await
        }
    });
    let answers = futures::future::join_all(cancels).await;
    for ((first, second), answer) in pairs.iter().zip(answers) {
        let end = harness.ended_message(first).await;
        match end["state"].as_str().unwrap() {
            "done" => assert_eq!(end["reason"], serde_json::Value::Null, "{end}"),
            "cancelled" => assert_eq!(end["reason"], "cancelled", "{end}"),
            other => panic!("{other}: {end}, after {answer}"),
        }
        let next = harness.ended_message(second).await;
        assert_eq!(next["state"], "done", "{next}");
        let again = harness.post(&format!("/v1/messages/{first}/cancel")).await;
        assert_eq!(again, end);
    }
    env.daemon.kill();
    env.daemon.respawn().await;
    for (first, second) in &pairs {
        let end = harness.get_message(first).await.1;
        assert!(["done", "cancelled"].contains(&end["state"].as_str().unwrap()));
        assert_eq!(harness.get_message(second).await.1["state"], "done");
    }
}

/// The turn Ocean carries on after a restart, and a report that arrives later,
/// run as the person's own chat: the model gets the same system prompt and
/// tools, and the chat stays in the list under its own client.
#[tokio::test]
async fn a_restart_and_a_report_leave_a_persons_chat_as_it_was() {
    use serde_json::{json, Value};

    for client in ["tui", "surface-web"] {
        let harness = Harness::start().await;
        assert_eq!(harness.get("/health").await["clients"], 1);
        let env = harness.fault_env();
        let send = async |sender: &str, session: &Value, prompt: &str| {
            let turn = json!({
                "session_id": session,
                "prompt": prompt,
                "cwd": harness.root,
                "client_type": sender,
            });
            let (mut status, mut answer) = harness.post_turn(&turn).await;
            tokio::time::timeout(DEFAULT_DEADLINE, async {
                // The turn before this one is still ending.
                while status == 409 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    (status, answer) = harness.post_turn(&turn).await;
                }
            })
            .await
            .expect("the chat never became free");
            assert_eq!(status, 202, "{answer}");
            answer["session_id"].clone()
        };
        let request = async |nth: usize| {
            env.stub.wait_hits(nth).await;
            env.stub.last_request()
        };

        env.stub.set(StubMode::Paused);
        let session = send(client, &Value::Null, "soak-turn-1").await;
        let typed = request(1).await;
        env.daemon.kill();
        env.stub.set(StubMode::Normal);
        env.daemon.respawn().await;
        let continued = request(2).await;
        send("agentsworld-wake", &session, "soak-turn-2").await;
        let reported = request(3).await;

        assert_eq!(typed["messages"][0]["role"], "system");
        let flag = ocean_core::clients::client(Some(client)).flag;
        for later in [continued, reported] {
            assert_eq!(later["messages"][0], typed["messages"][0], "{client}");
            assert_eq!(later["tools"], typed["tools"], "{client}");
            let message = later["messages"].as_array().unwrap().last().unwrap();
            let text = message["content"].to_string();
            assert!(text.contains(&format!("[{flag}] ")), "{text}");
            assert!(!text.contains("surface switch"), "{text}");
        }
        let chats = harness.get("/v1/sessions?interactive=true").await;
        assert_eq!(chats["sessions"][0]["id"], session, "{chats}");
        assert_eq!(chats["sessions"][0]["client_type"], client);
        let path = format!("/v1/sessions/{}", session.as_str().unwrap());
        let profile = &harness.get(&path).await["session"]["client_profile"];
        assert_eq!(profile["name"], client, "{profile}");
        assert_eq!(profile["source"], "built-in", "{profile}");
    }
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

// ---------------------------------------------------------------------------
// Model unload/reload and simulated sleep/wake (#2220)
// ---------------------------------------------------------------------------

const WINDOW: Duration = Duration::from_millis(300);

/// Unload with no reload: every turn keeps failing visibly.
struct NeverReloadedFault;

#[async_trait::async_trait(?Send)]
impl Fault for NeverReloadedFault {
    fn kind(&self) -> FaultKind {
        FaultKind::ModelReload
    }
    async fn inject(&self, env: &FaultEnv<'_>) {
        env.stub.set(StubMode::Unloaded);
    }
}

/// A model that hangs while "reloading" instead of answering the unload error.
struct HangWhileReloadingFault;

#[async_trait::async_trait(?Send)]
impl Fault for HangWhileReloadingFault {
    fn kind(&self) -> FaultKind {
        FaultKind::ModelReload
    }
    async fn inject(&self, env: &FaultEnv<'_>) {
        env.stub.set(StubMode::Freeze);
    }
    fn probe_during(&self) -> bool {
        true
    }
}

/// Sleep that is never followed by a wake: the stub stays paused.
struct NeverWakesFault;

#[async_trait::async_trait(?Send)]
impl Fault for NeverWakesFault {
    fn kind(&self) -> FaultKind {
        FaultKind::SleepWake
    }
    async fn inject(&self, env: &FaultEnv<'_>) {
        env.stub.set(StubMode::Paused);
    }
}

/// Wraps [`SleepWakeFault`] and records whether the daemon really was stopped
/// (`T` in `ps`) right before the wake.
struct ObservedSleepFault {
    inner: SleepWakeFault,
    was_stopped: Arc<AtomicBool>,
}

#[async_trait::async_trait(?Send)]
impl Fault for ObservedSleepFault {
    fn kind(&self) -> FaultKind {
        self.inner.kind()
    }
    async fn inject(&self, env: &FaultEnv<'_>) {
        self.inner.inject(env).await;
    }
    fn window(&self) -> Option<Duration> {
        self.inner.window()
    }
    async fn restore(&self, env: &FaultEnv<'_>) {
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &env.daemon.pid().to_string()])
            .output()
            .expect("run ps");
        let stat = String::from_utf8_lossy(&out.stdout);
        self.was_stopped
            .store(stat.trim_start().starts_with('T'), Ordering::SeqCst);
        self.inner.restore(env).await;
    }
}

fn assert_transcript_intact(harness: &Harness) {
    let history = harness.stub().last_history();
    let tokens: Vec<_> = history.iter().map(String::as_str).collect();
    assert!(
        tokens.contains(&"soak-turn-1")
            && tokens.last().is_some_and(|t| t.starts_with("soak-turn-")),
        "session transcript lost across the fault: {tokens:?}"
    );
    assert!(tokens.len() >= 2, "{tokens:?}");
}

#[tokio::test]
async fn model_reload_resumes_with_transcript_intact() {
    let mut harness = Harness::start().await;
    let report = run_one_on(
        &mut harness,
        || Box::new(ModelReloadFault { window: WINDOW }),
        DEFAULT_DEADLINE,
    )
    .await;
    let record = &report.faults[0];
    assert_eq!(record.kind, FaultKind::ModelReload);
    assert_eq!(record.outcome, FaultOutcome::Resumed, "{record:?}");
    // The in-window turn failed visibly rather than silently.
    assert!(
        record.detail.contains("during the fault: Escalated"),
        "{record:?}"
    );
    assert_transcript_intact(&harness);
    report.assert_no_silent_stall();
}

#[tokio::test]
async fn model_reload_never_back_is_escalated_with_a_reason() {
    let report = run_one(|| Box::new(NeverReloadedFault), DEFAULT_DEADLINE).await;
    let record = &report.faults[0];
    assert_eq!(record.outcome, FaultOutcome::Escalated, "{record:?}");
    assert!(!record.detail.is_empty() && !record.detail.starts_with("baseline"));
    report.assert_no_silent_stall();
}

#[tokio::test]
async fn model_reload_hang_is_silent_stall() {
    let report = run_one(|| Box::new(HangWhileReloadingFault), Duration::from_secs(8)).await;
    let record = &report.faults[0];
    assert_eq!(record.outcome, FaultOutcome::SilentStall, "{record:?}");
    assert!(record.detail.starts_with("during fault:"), "{record:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn sleep_wake_sigstop_resumes_via_last_event_id_replay() {
    let was_stopped = Arc::new(AtomicBool::new(false));
    let observed = was_stopped.clone();
    let mut harness = Harness::start().await;
    let make = move || -> Box<dyn Fault> {
        Box::new(ObservedSleepFault {
            inner: SleepWakeFault::new(WINDOW),
            was_stopped: observed.clone(),
        })
    };
    let report = harness
        .run(
            &one_fault_schedule(),
            Pacing::Instant,
            DEFAULT_DEADLINE,
            &move |_| make(),
        )
        .await;
    let record = &report.faults[0];
    assert_eq!(record.kind, FaultKind::SleepWake);
    assert_eq!(record.outcome, FaultOutcome::Resumed, "{record:?}");
    assert!(
        was_stopped.load(Ordering::SeqCst),
        "daemon was not SIGSTOPped during the window"
    );
    assert_transcript_intact(&harness);
    report.assert_no_silent_stall();
}

#[tokio::test]
async fn sleep_wake_stub_pause_fallback_resumes() {
    let report = run_one(
        || Box::new(SleepWakeFault::stub_only(WINDOW)),
        DEFAULT_DEADLINE,
    )
    .await;
    let record = &report.faults[0];
    assert_eq!(record.outcome, FaultOutcome::Resumed, "{record:?}");
    report.assert_no_silent_stall();
}

#[tokio::test]
async fn sleep_wake_without_wake_is_silent_stall() {
    let report = run_one(|| Box::new(NeverWakesFault), Duration::from_secs(8)).await;
    let record = &report.faults[0];
    assert_eq!(record.outcome, FaultOutcome::SilentStall, "{record:?}");
}
