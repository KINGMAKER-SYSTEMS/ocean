//! Extensions beside ordinary turns: section 20 of the Stage A manifest. The turns
//! go through the daemon's router with a scripted model, and the service keeps
//! every frame it gets.

use std::path::Path;

use ocean_agent_sdk::extension_lifecycle::{
    decode_frame, encode_frame, HostHello, Lag, LifecycleEvent, Ping, Ready, Reset, Shutdown,
};
use serde::Serialize;

use super::*;
use crate::{
    extension_lifecycle::LifecycleSource,
    scripted_model::{with_model, PROMPT},
    tests::{
        canonical_test_workspace, process_env_guard_async, write_agent_fixture, TestEnvRestore,
    },
};

/// Everything Ocean says.
const ALL: &str = r#"["daemon_started","session_started","turn_started","permission_requested","permission_resolved","tool_started","tool_finished","turn_finished","daemon_stopping"]"#;
const RECORDING: &str =
    include_str!("../../../../tests/fixtures/extension-registry/recording-service.sh");

type Script<'a> = &'a [(&'static str, Value)];

/// What a turn reads from the environment, which all tests share.
struct Settings {
    _before: TestEnvRestore,
    _lock: MutexGuard<'static, ()>,
}

/// A daemon that asks before it runs a tool, with a model that makes these calls.
async fn start(script: Script<'_>) -> (Daemon, Settings) {
    let mut daemon = Daemon::start().await;
    let lock = process_env_guard_async().await;
    let folder = daemon.fixture.config.path();
    let values = [
        ("OCEAN_CONFIG_DIR", folder.to_path_buf()),
        ("OCEAN_AGENTS_DIR", folder.join("agents")),
        ("OCEAN_AUTH_FILE", folder.join("auth.json")),
        ("OCEAN_CODEX_AUTH_FILE", folder.join("codex-auth.json")),
        ("OCEAN_LONGHOUSE_PREPARE", "0".into()),
    ];
    let settings = Settings {
        _before: TestEnvRestore::capture(&values.each_ref().map(|(name, _)| *name)),
        _lock: lock,
    };
    for (name, value) in values {
        std::env::set_var(name, value);
    }
    // The other tests allow everything, so without this nothing asks.
    write_agent_fixture(&folder.join("agents"), "careful", "yolo = false", None);
    with_model(&mut daemon.state, script);
    (daemon, settings)
}

impl Daemon {
    fn folder(&self) -> &Path {
        self.fixture.config.path()
    }

    /// Starts a turn in `folder`, in this session or a new one.
    async fn begin(&self, folder: &Path, session: &Value) -> Value {
        let cwd = canonical_test_workspace(folder);
        let body = json!({"prompt": PROMPT, "cwd": cwd, "session_id": session, "agent": "careful"});
        let (status, turn) = self.send(change("/v1/agent/turns", &body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{turn}");
        turn
    }

    /// What Ocean told extensions about the session of this turn.
    fn facts(&self, turn: &Value) -> Vec<Value> {
        let facts = self.state.extension_lifecycle.attach().retained;
        let facts = facts.iter().map(|fact| json!(fact));
        facts
            .filter(|fact| fact["scope"]["session_id"] == turn["session_id"])
            .collect()
    }

    async fn ended(&self, turn: &Value) {
        eventually("the turn ends", || {
            self.facts(turn).iter().any(|fact| {
                fact["kind"] == "turn_finished" && fact["scope"]["turn_id"] == turn["turn_id"]
            })
        })
        .await;
        // A turn holds its session a little longer than that.
        let session = serde_json::from_value(turn["session_id"].clone()).unwrap();
        drop(self.state.runtime.session_operation(session).await);
    }

    /// A whole turn, and all that an app sees of it apart from its ids.
    async fn turn(&self, folder: &Path, session: &Value) -> (Value, Vec<Value>) {
        let events = || self.state.agent_events.subscribe_with_full_replay().0;
        let before = events().len();
        let turn = self.begin(folder, session).await;
        self.ended(&turn).await;
        let mut answer = turn.clone();
        for id in ["turn_id", "session_id", "event_id_prefix"] {
            answer.as_object_mut().unwrap().remove(id);
        }
        let events = events().split_off(before);
        let events = events
            .iter()
            .map(|event| json!(event.event)["type"].clone());
        let shown = std::iter::once(answer).chain(events).collect();
        (turn, shown)
    }

    /// Answers the next question of this turn.
    async fn answer(&self, turn: &Value, mut decision: Value) {
        let question = async {
            loop {
                for waiter in self.state.permissions.read().await.values() {
                    if json!(waiter.status.request_id) == turn["turn_id"] {
                        return waiter.status.permission_id;
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let question = tokio::time::timeout(PATIENCE, question);
        let question = question.await.expect("a question");
        decision["permission_id"] = json!(question);
        let uri = format!("/v1/permissions/{question}/decision");
        let (status, answered) = self.send(change(&uri, &decision)).await;
        assert_eq!(status, StatusCode::OK, "{answered}");
    }

    /// Installs, trusts and enables a package with this service.
    async fn run(&self, service: &str) -> Service {
        let path = self.fixture.package_with(ID, ID, ALL, service);
        let revision = self.accept(ID, &path).await;
        self.switch("enable", revision).await;
        self.service(ID).await
    }

    /// Enables or disables the package at this revision.
    async fn switch(&self, verb: &str, revision: u64) {
        let request = change(&format!("/v1/extensions/{ID}/{verb}"), &globally(revision));
        let (status, switched) = self.send(request).await;
        assert_eq!(status, StatusCode::OK, "{switched}");
        assert_eq!(switched["mutation"]["state_revision"], revision + 1);
    }

    fn data(&self, name: &str) -> PathBuf {
        self.state_folder(ID).join("data").join(name)
    }

    /// Every frame that this process of the service got.
    fn frames(&self, service: &Service) -> Vec<Value> {
        let frames = fs::read_to_string(self.data("frames")).unwrap_or_default();
        let own = format!("{} ", service.pid);
        // The last line can be unfinished.
        let whole = frames.rsplit_once('\n').map_or("", |(whole, _)| whole);
        let lines = whole.lines().filter_map(|line| line.strip_prefix(&own));
        lines.map(checked).collect()
    }

    /// The events of a session that this process of the service got.
    fn heard(&self, service: &Service, turn: &Value) -> Vec<Value> {
        let mut frames = self.frames(service);
        frames.retain(|frame| frame["scope"]["session_id"] == turn["session_id"]);
        frames
    }

    async fn hears_the_end_of(&self, service: &Service, turn: &Value) {
        eventually("the service hears that the turn ended", || {
            let heard = self.heard(service, turn);
            heard
                .last()
                .is_some_and(|last| last["kind"] == "turn_finished")
        })
        .await;
    }

    /// Waits until the service saved this as its place, the end of `turn`.
    async fn keeps_its_place(&self, service: &Service, turn: &Value) {
        self.hears_the_end_of(service, turn).await;
        let end = self.heard(service, turn).pop().unwrap()["sequence"].clone();
        let end = format!(" {}\n", end.as_str().unwrap());
        eventually("the service saves its place", || {
            fs::read_to_string(self.data("place")).is_ok_and(|place| place.ends_with(&end))
        })
        .await;
    }

    /// Why this process was told to forget its place.
    async fn reset(&self, service: &Service) -> Value {
        let reset = || {
            let mut frames = self.frames(service).into_iter();
            frames.find(|frame| frame["frame"] == "reset")
        };
        eventually("the service is reset", || reset().is_some()).await;
        reset().unwrap()["reason"].clone()
    }

    /// Every process that the service had, with its helpers.
    fn processes(&self) -> Vec<libc::pid_t> {
        let started = fs::read_to_string(self.data("started")).unwrap();
        let pids = started.split_whitespace();
        pids.map(|pid| pid.parse().unwrap()).collect()
    }

    async fn all_gone(&self) {
        let processes = self.processes();
        eventually("the service and its helpers are gone", || {
            processes.iter().all(|pid| !alive(*pid))
        })
        .await;
    }

    /// Ends every start of the service until Ocean gives up on it.
    async fn crash_until_given_up(&self, service: &Service) {
        fs::write(self.data("crash"), "").unwrap();
        kill(service);
        let uri = format!("/v1/extensions/{ID}/status");
        let given_up = async {
            while self.get(&uri).await.1["services"][0]["state"] != "circuit_open" {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let given_up = tokio::time::timeout(PATIENCE, given_up).await;
        given_up.expect("Ocean goes on starting it");
        self.all_gone().await;
        fs::remove_file(self.data("crash")).unwrap();
    }
}

fn kill(service: &Service) {
    // SAFETY: this is the running service of this test.
    assert_eq!(unsafe { libc::kill(service.pid, libc::SIGKILL) }, 0);
}

/// A frame of the host, which has to have the one form that the protocol gives it.
fn checked(line: &str) -> Value {
    fn same<T: serde::de::DeserializeOwned + Serialize>(line: &[u8]) -> bool {
        decode_frame::<T>(line).is_ok_and(|frame| encode_frame(&frame).unwrap() == line)
    }
    let bytes = format!("{line}\n").into_bytes();
    let frame: Value = serde_json::from_str(line).unwrap();
    let valid = match frame["frame"].as_str().unwrap() {
        "host_hello" => same::<HostHello>(&bytes),
        "ready" => same::<Ready>(&bytes),
        "event" => same::<LifecycleEvent>(&bytes),
        "lag" => same::<Lag>(&bytes),
        "reset" => same::<Reset>(&bytes),
        "ping" => same::<Ping>(&bytes),
        "shutdown" => same::<Shutdown>(&bytes),
        _ => false,
    };
    assert!(valid, "{line}");
    frame
}

fn kinds(events: &[Value]) -> Vec<&str> {
    let kinds = events.iter().map(|event| event["kind"].as_str().unwrap());
    kinds.collect()
}

/// Steps 5, 7, 9 and 14: a turn looks the same with, beside and without the
/// service. The service hears of the turns while it is on, but of nothing that
/// anybody wrote, and never of the time when it was off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_service_hears_of_the_turns_that_run_while_it_is_on() {
    let (daemon, _settings) = start(&[]).await;
    let folder = daemon.folder();
    let (_, alone) = daemon.turn(folder, &Value::Null).await;
    assert_eq!(alone.last().unwrap(), "turn_finished", "{alone:?}");

    let first = daemon.run(RECORDING).await;
    let (new, shown) = daemon.turn(folder, &Value::Null).await;
    assert_eq!(shown, alone);
    daemon.hears_the_end_of(&first, &new).await;
    let new_session = daemon.heard(&first, &new);
    assert_eq!(
        kinds(&new_session),
        ["session_started", "turn_started", "turn_finished"]
    );
    let (again, _) = daemon.turn(folder, &new["session_id"]).await;
    eventually("the service hears of the second turn", || {
        daemon.heard(&first, &again).len() == 5
    })
    .await;
    assert_eq!(
        kinds(&daemon.heard(&first, &again)[3..]),
        ["turn_started", "turn_finished"]
    );
    let raw = fs::read_to_string(daemon.data("frames")).unwrap();
    for private in [PROMPT, &canonical_test_workspace(folder)] {
        assert!(!raw.contains(private), "{private}");
    }

    daemon.switch("disable", 3).await;
    assert!(!first.alive(), "answered before the service was gone");
    daemon.all_gone().await;
    let last = daemon.frames(&first).pop().unwrap();
    assert_eq!([&last["frame"], &last["reason"]], ["shutdown", "disabled"]);
    let (missed, _) = daemon.turn(folder, &Value::Null).await;

    // It still has its place from before, which counts no more.
    daemon.switch("enable", 4).await;
    let second = daemon.service(ID).await;
    assert_eq!(daemon.reset(&second).await, "activation_changed");
    let (next, _) = daemon.turn(folder, &Value::Null).await;
    daemon.hears_the_end_of(&second, &next).await;
    assert!(daemon.heard(&second, &missed).is_empty());

    daemon.stop().await;
    daemon.all_gone().await;
    let mut daemon = daemon.restart().await;
    with_model(&mut daemon.state, &[]);
    let folder = daemon.folder();
    let third = daemon.service(ID).await;
    assert_eq!(daemon.reset(&third).await, "boot_changed");
    assert_ne!(
        daemon.frames(&third)[0]["daemon_boot_id"],
        daemon.frames(&second)[0]["daemon_boot_id"]
    );

    daemon.switch("disable", 5).await;
    assert_committed(daemon.send(remove(ID, 6, true)).await, 200, 7, DONE);
    let (_, shown) = daemon.turn(folder, &Value::Null).await;
    assert_eq!(shown, alone);
    daemon.stop().await;
    daemon.fixture.assert_no_canary_ran();
}

/// Step 5 with tools: Ocean tells which tool asked, how that was answered and how
/// the tool ended, by ids of its own, and nothing else about it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_service_hears_that_a_tool_ran_but_not_what_it_did() {
    let target = tempfile::tempdir().unwrap();
    let target = target.path().join("private-name.txt");
    let script = [
        (
            "write",
            json!({"path": target, "content": "private content"}),
        ),
        ("bash", json!({"command": "sleep 301"})),
    ];
    let (daemon, _settings) = start(&script).await;
    let service = daemon.run(RECORDING).await;
    // Questions and tools are told by two parts of Ocean, each in its own order.
    let told = |turn: &Value| {
        let heard = daemon.heard(&service, turn).into_iter();
        let (questions, rest): (Vec<_>, Vec<_>) = heard
            .map(|event| {
                let metadata = &event["metadata"];
                json!([event["kind"], metadata["tool_name"], metadata["outcome"]])
            })
            .partition(|told| told[0].as_str().unwrap().starts_with("permission"));
        json!([questions, rest])
    };

    // One tool runs to its end, and the other until somebody stops the turn.
    let turn = daemon.begin(daemon.folder(), &Value::Null).await;
    let allow = json!({"decision": "allow"});
    daemon.answer(&turn, allow.clone()).await;
    daemon.answer(&turn, allow).await;
    eventually("the second tool runs", || {
        let kinds = daemon.facts(&turn);
        let running = kinds.iter().filter(|fact| fact["kind"] == "tool_started");
        running.count() == 2
    })
    .await;
    let cancel = format!("/v1/requests/{}/cancel", turn["turn_id"].as_str().unwrap());
    let (status, cancelled) = daemon.send(change(&cancel, &json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    daemon.hears_the_end_of(&service, &turn).await;
    assert!(target.exists());
    assert_eq!(
        told(&turn),
        json!([
            [
                ["permission_requested", "write", null],
                ["permission_resolved", null, "allowed"],
                ["permission_requested", "bash", null],
                ["permission_resolved", null, "allowed"],
            ],
            [
                ["session_started", null, null],
                ["turn_started", null, null],
                ["tool_started", "write", null],
                ["tool_finished", "write", "success"],
                ["tool_started", "bash", null],
                ["tool_finished", "bash", "cancelled"],
                ["turn_finished", null, "cancelled"],
            ],
        ])
    );
    for id in ["permission_id", "tool_call_id"] {
        let mut ids: Vec<Uuid> = daemon
            .heard(&service, &turn)
            .iter()
            .filter_map(|event| event["scope"][id].as_str())
            .map(|id| id.parse().unwrap())
            .collect();
        ids.dedup();
        assert_eq!(ids.len(), 2, "both ends of a call have its id");
    }

    // A tool that was refused never ran.
    fs::remove_file(&target).unwrap();
    let turn = daemon.begin(daemon.folder(), &Value::Null).await;
    let deny = json!({"decision": "deny", "reason": "private reason"});
    daemon.answer(&turn, deny.clone()).await;
    daemon.answer(&turn, deny).await;
    daemon.hears_the_end_of(&service, &turn).await;
    assert!(!target.exists());
    assert_eq!(
        told(&turn),
        json!([
            [
                ["permission_requested", "write", null],
                ["permission_resolved", null, "denied"],
                ["permission_requested", "bash", null],
                ["permission_resolved", null, "denied"],
            ],
            [
                ["session_started", null, null],
                ["turn_started", null, null],
                ["turn_finished", null, "completed"],
            ],
        ])
    );
    let raw = fs::read_to_string(daemon.data("frames")).unwrap();
    for private in ["private", "sleep 301", PROMPT] {
        assert!(!raw.contains(private), "{private}");
    }
    daemon.stop().await;
}

/// Step 7: a project that is added later stays silent about what happened before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_project_that_joins_brings_none_of_its_past() {
    let (daemon, _settings) = start(&[]).await;
    let (one, two) = (daemon.project("one").await, daemon.project("two").await);
    let folder = |name: &str| daemon.folder().join(name);
    let path = daemon.fixture.package_with(ID, ID, ALL, RECORDING);
    let revision = daemon.accept(ID, &path).await;
    let enabled = daemon.send(in_project("enable", &one, revision)).await;
    assert_committed(enabled, 200, revision + 1, DONE);
    let first = daemon.service(ID).await;

    let (outside, _) = daemon.turn(&folder("two"), &Value::Null).await;
    let (inside, _) = daemon.turn(&folder("one"), &Value::Null).await;
    daemon.keeps_its_place(&first, &inside).await;
    assert!(daemon.heard(&first, &outside).is_empty());

    // Without a place it gets everything that this activation may hear of.
    fs::remove_file(daemon.data("place")).unwrap();
    let enabled = daemon.send(in_project("enable", &two, revision + 1)).await;
    assert_committed(enabled, 200, revision + 2, REAPED);
    let second = daemon.service(ID).await;
    assert_ne!(second.epoch, first.epoch);
    let (joined, _) = daemon.turn(&folder("two"), &Value::Null).await;
    daemon.hears_the_end_of(&second, &joined).await;
    assert_eq!(
        daemon.heard(&second, &joined)[0]["scope"]["project_id"],
        two
    );
    for past in [outside, inside] {
        assert!(daemon.heard(&second, &past).is_empty());
    }
    daemon.stop().await;
}

/// Step 6: a service that stops reading fills its pipe and its queue. Ocean goes on
/// at once with what it does, also with a question that was open at that moment.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_service_that_stops_reading_holds_up_no_turn() {
    let file = tempfile::tempdir().unwrap();
    let write = json!({"path": file.path().join("file"), "content": "ok"});
    let (daemon, _settings) = start(&[("write", write)]).await;
    let deaf = format!(
        "#!/bin/sh\nread -r hello\nprintf '%s\\n' '{{\"protocol\":\"ocean.extension.service\",\"version\":1,\"frame\":\"service_hello\",\"subscriptions\":{ALL},\"resume\":null}}'\nread -r ready\nexec sleep 300\n"
    );
    let service = daemon.run(&deaf).await;
    let open = daemon.begin(daemon.folder(), &Value::Null).await;
    eventually("the turn asks", || {
        kinds(&daemon.facts(&open)).contains(&"permission_requested")
    })
    .await;

    // Far more than a pipe and the queue of 256 frames hold.
    let lifecycle = &daemon.state.extension_lifecycle;
    for _ in 0..1_000 {
        lifecycle.publish(LifecycleSource::ExplicitSessionCreated {
            succeeded: true,
            scope: lifecycle.source_scope(None, Some(Uuid::new_v4()), None, None, None),
            stamp: crate::lifecycle_stamp(),
            title: String::new(),
            cwd: String::new(),
        });
    }
    // A publisher that waited for the service would return only after Ocean gave the
    // connection up, which it does when a write was blocked for two seconds.
    let uri = format!("/v1/extensions/{ID}/status");
    let (_, status) = daemon.get(&uri).await;
    assert_eq!(status["services"][0]["state"], "healthy", "{status}");
    let allow = json!({"decision": "allow"});
    daemon.answer(&open, allow.clone()).await;
    daemon.ended(&open).await;
    assert!(file.path().join("file").exists());
    let turns: Vec<_> = (0..20)
        .map(|_| {
            let (daemon, allow) = (daemon.clone(), allow.clone());
            tokio::spawn(async move {
                let turn = daemon.begin(daemon.folder(), &Value::Null).await;
                daemon.answer(&turn, allow).await;
                daemon.ended(&turn).await;
                daemon.facts(&turn).pop().unwrap()
            })
        })
        .collect();
    for turn in turns {
        assert_eq!(turn.await.unwrap()["metadata"]["outcome"], "completed");
    }

    eventually("Ocean ends the service", || !service.alive()).await;
    daemon.stop().await;
}

/// Steps 6 and 8: after a crash the service goes on from its place. After five
/// failures in a minute it stays off, with nothing of it left, until somebody
/// switches it on again or Ocean starts again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_service_that_crashed_goes_on_from_its_place_until_ocean_gives_up_on_it() {
    let (daemon, _settings) = start(&[]).await;
    let folder = daemon.folder();
    let first = daemon.run(RECORDING).await;
    let (done, _) = daemon.turn(folder, &Value::Null).await;
    daemon.keeps_its_place(&first, &done).await;
    // From now on its place stays where it is.
    fs::write(daemon.data("freeze"), "").unwrap();
    let (lost, _) = daemon.turn(folder, &Value::Null).await;
    daemon.hears_the_end_of(&first, &lost).await;
    let helpers = daemon.processes();
    kill(&first);
    eventually("the service is gone with its helper", || {
        helpers.iter().all(|pid| !alive(*pid))
    })
    .await;
    let second = daemon.service(ID).await;
    assert_ne!(second.pid, first.pid);
    assert_eq!(second.epoch, first.epoch);
    daemon.hears_the_end_of(&second, &lost).await;
    assert_eq!(
        kinds(&daemon.heard(&second, &lost)),
        ["session_started", "turn_started", "turn_finished"]
    );
    assert!(daemon.heard(&second, &done).is_empty());
    let frames = daemon.frames(&second);
    assert!(frames.iter().all(|frame| frame["frame"] != "reset"));

    daemon.crash_until_given_up(&second).await;
    daemon.switch("disable", 3).await;
    daemon.switch("enable", 4).await;
    let third = daemon.service(ID).await;
    assert_ne!(third.epoch, first.epoch);

    daemon.crash_until_given_up(&third).await;
    daemon.stop().await;
    let daemon = daemon.restart().await;
    assert!(daemon.service(ID).await.alive());
    daemon.stop().await;
    daemon.all_gone().await;
}

/// Section 19.1: extensions hear of Ocean by a way of their own, which has nothing
/// of the Observatory or of the apps' event streams, and those know nothing of it.
#[test]
fn extensions_and_the_observatory_share_nothing() {
    for (source, foreign) in [
        (
            include_str!("../../../extension_lifecycle.rs"),
            ["bservatory", "EventBus", "agent_events"],
        ),
        (
            include_str!("../../../extension_service.rs"),
            ["bservatory", "EventBus", "agent_events"],
        ),
        (
            include_str!("../../../observatory.rs"),
            [
                "extension_lifecycle",
                "extension_service",
                "LifecycleDispatcher",
            ],
        ),
        (
            include_str!("../../../observatory_adapter.rs"),
            [
                "extension_lifecycle",
                "extension_service",
                "LifecycleDispatcher",
            ],
        ),
        (
            include_str!("../../../observatory_auth.rs"),
            [
                "extension_lifecycle",
                "extension_service",
                "LifecycleDispatcher",
            ],
        ),
    ] {
        for name in foreign {
            assert!(!source.contains(name), "{name}");
        }
    }
}
