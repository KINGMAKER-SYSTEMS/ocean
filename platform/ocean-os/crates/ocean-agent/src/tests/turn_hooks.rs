//! `TurnEnd` and `Notification` hooks of a runtime.
use super::*;
use crate::turn_hooks::next_event;
use serde_json::{json, Value};
use std::time::Duration;

/// A config folder whose hooks write what they are told into a file.
struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new() -> Self {
        let fixture = Self(tempfile::tempdir().unwrap());
        fixture.settings(&format!(
            "{}{}",
            fixture.hook("TurnEnd"),
            fixture.hook("Notification")
        ));
        fixture
    }

    fn settings(&self, text: &str) {
        std::fs::write(self.0.path().join("ocean.toml"), text).unwrap();
    }

    fn hook(&self, event: &str) -> String {
        let told = self.0.path().join("told");
        format!(
            "[[hooks.{event}]]\ncommand = \"/bin/sh\"\n\
             args = ['-c', 'printf \"%s\\n\" \"$(cat)\" >> \"$0\"', {told:?}]\n"
        )
    }

    fn runtime(&self) -> AgentRuntime {
        let provider = provider_config(ProviderId::Fake, "fake-ok", false);
        runtime(self.0.path().to_owned(), provider)
    }

    fn told(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.0.path().join("told")).unwrap_or_default();
        text.split_inclusive('\n')
            .filter(|line| line.ends_with('\n'))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// What was told, once it is `count` things and stays so.
    async fn wait(&self, count: usize) -> Vec<Value> {
        for _ in 0..400 {
            if self.told().len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let told = self.told();
        assert_eq!(told.len(), count, "{told:?}");
        told
    }
}

/// Admit a turn as the daemon does, before the agent runs.
async fn admitted(runtime: &AgentRuntime) -> (SessionOperationLease, RequestId) {
    let lease = runtime.session_operation(SessionId::new_v4()).await;
    let request_id = RequestId::new_v4();
    let client = Some("tui".to_owned());
    let provenance = TurnProvenance {
        agent: Some("builder".into()),
        ..Default::default()
    };
    runtime
        .record_new_provenanced_turn_started_with_lease(
            &lease, request_id, "hello", "/", client, provenance,
        )
        .unwrap();
    (lease, request_id)
}

fn response(lease: &SessionOperationLease, id: RequestId, ok: bool, why: &str) -> PromptResponse {
    PromptResponse {
        ok,
        request_id: Some(id),
        session_id: Some(lease.session_id()),
        code: None,
        stop_reason: why.into(),
        model_rounds: 1,
        wall_ms: 0,
        stdout: String::new(),
        terminal_error: None,
        stderr: String::new(),
        cwd: String::new(),
        usage: TokenUsage::default(),
        tool_activity: String::new(),
    }
}

#[tokio::test]
async fn each_ending_is_told_once_and_only_after_the_session_is_free() {
    let fixture = Fixture::new();
    let runtime = fixture.runtime();
    let endings = [
        (true, "stop", "completed"),
        (false, "provider_error", "failed"),
        (false, "cancelled", "cancelled"),
        (false, "max_turns", "max_turns"),
        (true, "repeat", "repeat"),
    ];
    for (count, (ok, why, outcome)) in (1..).zip(endings) {
        let (lease, id) = admitted(&runtime).await;
        let result = response(&lease, id, ok, why);
        // The agent saves the ending, and the daemon tries to again.
        for _ in 0..2 {
            runtime
                .record_turn_completed_with_lease(&lease, &result)
                .unwrap();
        }
        fixture.wait(count - 1).await;
        let session_id = lease.session_id();
        drop(lease);
        let told = fixture.wait(count).await;
        let told = told.last().unwrap();
        assert_eq!(told["hook_event_name"], "TurnEnd");
        assert_eq!(told["outcome"], outcome);
        assert_eq!(told["session_id"], json!(session_id));
        assert_eq!(told["turn_id"], json!(id));
        assert_eq!(told["kind"], "chat");
        assert_eq!(told["agent"], "builder");
        assert_eq!(told["cwd"], "/");
    }
}

#[tokio::test]
async fn a_turn_that_a_restart_cut_off_is_told_once_without_the_downtime() {
    let fixture = Fixture::new();
    fixture.settings(&format!("{}min_secs = 60\n", fixture.hook("TurnEnd")));
    let runtime = fixture.runtime();
    let (lease, id) = admitted(&runtime).await;
    // It was saved after three seconds, eight hours ago. How long it went on
    // after that is unknown, so `min_secs` does not leave it out.
    let mut session = runtime.session_write_for_test(lease.session_id());
    let turn = session.durable_turn.as_mut().unwrap();
    turn.started_ms -= 8 * 60 * 60 * 1000;
    session.updated_ms = turn.started_ms + 3000;
    runtime.save_session_for_test(session);
    drop(lease);
    fixture.wait(0).await;
    for _ in 0..2 {
        assert!(runtime.interrupt_unfinished_turns().is_empty());
    }
    let told = fixture.wait(1).await;
    assert_eq!(told[0]["outcome"], "interrupted");
    assert_eq!(told[0]["duration_ms"], 3000);
    assert_eq!(told[0]["turn_id"], json!(id));
}

#[tokio::test]
async fn a_slow_hook_delays_no_turn() {
    let fixture = Fixture::new();
    fixture.settings("[[hooks.TurnEnd]]\ncommand = 'sleep'\nargs = ['60']\n");
    let runtime = fixture.runtime();
    let turns = async {
        let first = runtime.prompt(prompt_req("one", None), PromptControl::yolo(false));
        let first = first.await;
        assert!(first.ok, "{}", first.stderr);
        let second = prompt_req("two", first.session_id);
        assert!(runtime.prompt(second, PromptControl::yolo(false)).await.ok);
    };
    let limit = Duration::from_secs(30);
    tokio::time::timeout(limit, turns)
        .await
        .expect("no waiting");
}

#[tokio::test]
async fn a_hook_that_nobody_waits_for_is_noted_as_well() {
    let fixture = Fixture::new();
    fixture.settings(
        "[[hooks.TurnEnd]]\nname = 'broken'\ncommand = '/bin/sh'\n\
         args = ['-c', 'echo canary; exit 2']\n",
    );
    let runtime = fixture.runtime();
    let (lease, id) = admitted(&runtime).await;
    let result = response(&lease, id, true, "stop");
    runtime
        .record_turn_completed_with_lease(&lease, &result)
        .unwrap();
    let session_id = lease.session_id();
    drop(lease);
    runtime.finish_turn_hooks().await;
    let hooks = runtime.hooks().await;
    let [noted] = &hooks.runs[..] else {
        panic!("{hooks:?}");
    };
    assert_eq!(noted.run.result.as_str(), "failed");
    assert_eq!(noted.run.subject.as_deref(), Some("completed"));
    let failure = noted.run.failure.as_deref();
    assert_eq!(failure, Some("it exited with status 2"));
    assert_eq!(noted.session_id, session_id.to_string());
    assert_eq!(noted.turn_id, id.to_string());
}

#[tokio::test]
async fn the_hooks_are_those_of_the_file_as_it_is_now() {
    let fixture = Fixture::new();
    fixture.settings("");
    let runtime = fixture.runtime();
    let end_a_turn = || async {
        let (lease, id) = admitted(&runtime).await;
        let result = response(&lease, id, true, "stop");
        runtime
            .record_turn_completed_with_lease(&lease, &result)
            .unwrap();
    };
    end_a_turn().await;
    fixture.wait(0).await;
    fixture.settings(&fixture.hook("TurnEnd"));
    end_a_turn().await;
    fixture.wait(1).await;

    // A slip of the pen does not silence the hooks that were there, and brings
    // back none that were taken out.
    fixture.settings("not = [toml");
    end_a_turn().await;
    fixture.wait(2).await;
    fixture.settings("");
    end_a_turn().await;
    fixture.wait(2).await;
    fixture.settings("not = [toml");
    end_a_turn().await;
    fixture.wait(2).await;
}

#[test]
fn a_new_mistake_in_a_hook_is_logged_once() {
    struct Log(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Log {
        fn write(&mut self, text: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(text);
            Ok(text.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let writer = Arc::clone(&log);
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || Log(Arc::clone(&writer)))
        .finish();
    // Alone, it could miss a line that a test on another thread logs first.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());

    let fixture = Fixture::new();
    let wrong = |name: &str| format!("{}match = ['{name}']\n", fixture.hook("TurnEnd"));
    fixture.settings(&wrong("start"));
    let hooks = fixture.runtime().turn_hooks;
    let logged = |text: &str| {
        fixture.settings(text);
        for _ in 0..2 {
            hooks.config();
        }
        String::from_utf8(std::mem::take(&mut *log.lock().unwrap())).unwrap()
    };
    tracing::subscriber::with_default(subscriber, || {
        // The start has logged this one.
        assert_eq!(logged(&wrong("start")), "");
        assert_eq!(logged(&fixture.hook("TurnEnd")), "");
        let line = logged(&wrong("fail"));
        assert_eq!(line.lines().count(), 1, "{line}");
        assert!(line.contains("hooks.TurnEnd, line 1: "), "{line}");
        let line = logged("not = [toml");
        assert_eq!(line.lines().count(), 1, "{line}");
        assert!(line.contains("the last hooks stay in effect"), "{line}");
        // Hooks do not depend on this section.
        assert_eq!(logged("[browser]\nmax_sessions = 0\n"), "");
    });
}

#[tokio::test]
async fn a_turn_that_needs_somebody_says_why() {
    let fixture = Fixture::new();
    let runtime = fixture.runtime();
    let (lease, id) = admitted(&runtime).await;
    let silence = Duration::from_millis(50);
    let hooks = &runtime.turn_hooks;
    let notices = hooks.notices(id, lease.session_id(), silence);
    let (events, mut received) = mpsc::unbounded_channel();
    let kinds = |told: Vec<Value>| -> Vec<String> {
        let kind = |told: &Value| told["notification_type"].as_str().unwrap().to_owned();
        told.iter().map(kind).collect()
    };
    let long = 8 * silence;

    let mut needed = runtime.somebody_needed();
    let mut is_told = || std::mem::replace(&mut needed, runtime.somebody_needed()).has_changed();
    assert!(!is_told().unwrap());

    // Somebody was asked, so the silence is explained.
    let asking = notices.ask_permission();
    assert!(is_told().unwrap());
    let quiet = tokio::time::timeout(long, next_event(Some(&notices), &mut received));
    assert!(quiet.await.is_err());
    assert_eq!(kinds(fixture.wait(1).await), ["permission_prompt"]);
    drop(asking);

    // Another try of the same turn does not say it again.
    for notices in [notices.clone(), notices.clone()] {
        let quiet = tokio::time::timeout(long, next_event(Some(&notices), &mut received));
        assert!(quiet.await.is_err());
    }
    assert_eq!(kinds(fixture.wait(2).await)[1], "silent");

    events
        .send(AgentEvent::ToolExecutionStart {
            session_id: None,
            tool_call_id: "call".into(),
            tool_name: "component_wait".into(),
            args: json!({"id": "form"}),
        })
        .unwrap();
    assert!(is_told().unwrap(), "silent");
    assert!(next_event(Some(&notices), &mut received).await.is_some());
    assert!(is_told().unwrap(), "a form");
    let told = fixture.wait(3).await;
    assert_eq!(told[2]["hook_event_name"], "Notification");
    assert_eq!(kinds(told)[2], "question");
}

fn tool_starts(id: &str, tool: &str) -> AgentEvent {
    AgentEvent::ToolExecutionStart {
        session_id: None,
        tool_call_id: id.into(),
        tool_name: tool.into(),
        args: json!({}),
    }
}

fn tool_ends(id: &str, tool: &str) -> AgentEvent {
    AgentEvent::ToolExecutionEnd {
        session_id: None,
        tool_call_id: id.into(),
        tool_name: tool.into(),
        is_error: false,
        content: Vec::new(),
        details: Value::Null,
    }
}

/// The list of running turns and the hooks mean the same by a silent turn.
#[tokio::test(start_paused = true)]
async fn a_turn_is_silent_later_while_a_tool_works_and_never_while_it_waits() {
    const MINUTE: Duration = Duration::from_secs(60);
    let fixture = Fixture::new();
    fixture.settings("");
    let runtime = fixture.runtime();
    let turn = RequestId::new_v4();
    assert_eq!(runtime.turn_signs(turn), None);
    let notices = runtime.turn_notices(turn, SessionId::new_v4());
    let (events, mut received) = mpsc::unbounded_channel();
    let mut hear = async |event| {
        events.send(event).unwrap();
        next_event(Some(&notices), &mut received).await.unwrap();
    };
    let after = async |minutes: u32| {
        tokio::time::advance(minutes * MINUTE).await;
        runtime.turn_signs(turn).unwrap()
    };

    assert!(!after(9).await.silent);
    assert!(after(1).await.silent);

    // A long build prints nothing.
    hear(tool_starts("a", "read")).await;
    hear(tool_starts("b", "bash")).await;
    let signs = after(29).await;
    assert_eq!((signs.silent, signs.tool.as_deref()), (false, Some("bash")));
    assert!(after(1).await.silent);
    hear(tool_ends("b", "bash")).await;
    assert_eq!(after(1).await.tool.as_deref(), Some("read"));
    hear(tool_ends("a", "read")).await;
    assert!(after(10).await.silent);

    let asking = notices.ask_permission();
    assert!(!after(60).await.silent);
    drop(asking);
    assert!(!after(9).await.silent, "the answer was a sign of life");

    hear(tool_starts("form", "component_wait")).await;
    let signs = after(60).await;
    let (call, _) = signs.question.unwrap();
    assert_eq!((call.as_str(), signs.silent), ("form", false));
    hear(tool_ends("form", "component_wait")).await;
    assert_eq!(after(0).await.question, None);

    drop(notices);
    assert_eq!(runtime.turn_signs(turn), None);
}

/// The event loop of a turn uses its notices.
#[tokio::test]
async fn a_silent_turn_is_noticed_while_it_runs() {
    struct Slow;
    #[async_trait]
    impl ocean_protocol::Provider for Slow {
        async fn stream(
            &self,
            _: &Model,
            _: &ocean_protocol::Context,
            _: &ocean_protocol::StreamOptions,
        ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Err(ocean_protocol::Error::Cancelled)
        }
    }
    let fixture = Fixture::new();
    let model = ocean_runtime::FAKE_TOOL_MODEL;
    let provider = provider_config(ProviderId::Fake, model, false);
    let mut runtime = runtime(fixture.0.path().to_owned(), provider);
    runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(Slow)));
    let id = SessionId::new_v4();
    let hooks = &runtime.turn_hooks;
    let notices = hooks.notices(RequestId::new_v4(), id, Duration::from_millis(300));
    let control = PromptControl::yolo(false).with_notices(Some(notices));
    let turn = runtime.prompt(prompt_req("hello", Some(id)), control);
    let told = tokio::select! {
        result = turn => panic!("the turn ended: {result:?}"),
        told = fixture.wait(1) => told,
    };
    assert_eq!(told[0]["notification_type"], "silent");
}

/// Every turn needs the hooks. While one asks the disk of a trusted project, the others do
/// not wait behind it.
#[tokio::test]
async fn nobody_waits_behind_a_turn_that_asks_a_dead_disk() {
    let fixture = Fixture::new();
    let root = fixture.0.path().canonicalize().unwrap().join("dead-hooks");
    std::fs::create_dir(&root).unwrap();
    let runtime = fixture.runtime();
    fixture.settings(&format!(
        "{}[[project_compatibility]]\nroot = {root:?}\nsources = [\"codex\"]\n",
        fixture.hook("TurnEnd")
    ));
    let disk = crate::dead_disk::DeadDisk::with("/dead-hooks");
    let hooks = runtime.turn_hooks.clone();
    let turn = tokio::spawn(async move { hooks.for_turn().await });
    while disk.looks().0 == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let begun = std::time::Instant::now();
    assert_eq!(runtime.turn_hooks.problems(), []);
    assert!(begun.elapsed() < Duration::from_secs(1));
    assert!(!turn.is_finished());
    turn.await.unwrap().unwrap();
}
