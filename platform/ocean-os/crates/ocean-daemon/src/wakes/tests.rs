use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicUsize, Ordering::SeqCst},
        Arc, Mutex,
    },
    time::Duration,
};

use axum::{extract::State, routing::get, Router};
use ocean_agent_sdk::AgentTurnStatus;
use ocean_core::{PermissionDecision, PermissionStatus, RequestState};
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Content, StopReason,
};
use ocean_store::{Job, JobEnd, JobState, SessionMessageState};
use serde_json::Value;
use tokio::{net::TcpListener, task::JoinHandle, time::timeout};

use super::*;
use crate::{
    agent_turn,
    jobs::tests::place,
    message_dispatcher,
    tests::{
        canonical_test_workspace, isolated_room_fixture_state, process_env_guard_async,
        write_agent_fixture, TestEnvRestore,
    },
};

const ENV: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "OCEAN_AGENTS_DIR",
    "OCEAN_AUTH_FILE",
    "OCEAN_CODEX_AUTH_FILE",
    "OCEAN_CONFIG_DIR",
    "OCEAN_LONGHOUSE_PREPARE",
    "OCEAN_MODEL",
    "OCEAN_YOLO",
    "OPENAI_API_KEY",
];

enum Answer {
    Fails,
    Never,
    /// All in one step.
    Calls(Vec<(&'static str, Value)>),
}

fn call(name: &'static str, arguments: Value) -> Answer {
    Answer::Calls(vec![(name, arguments)])
}

/// A model that says "done", unless it is told otherwise.
#[derive(Default)]
struct Model {
    next: Mutex<VecDeque<Answer>>,
    /// The tools that came with each request.
    asked: Mutex<Vec<Vec<String>>>,
    thought: Mutex<Vec<Option<ThinkingLevel>>>,
    /// The provider and the model that each request went to.
    ran_on: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl ocean_protocol::Provider for Model {
    async fn stream(
        &self,
        model: &ocean_protocol::Model,
        context: &ocean_protocol::Context,
        options: &ocean_protocol::StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let mut tools: Vec<_> = context.tools.iter().map(|tool| tool.name.clone()).collect();
        tools.sort();
        let ran_on = format!("{}/{}", model.provider, model.id);
        self.ran_on.lock().unwrap().push(ran_on);
        self.asked.lock().unwrap().push(tools);
        self.thought.lock().unwrap().push(options.reasoning);
        let next = self.next.lock().unwrap().pop_front();
        let (content, reason) = match next {
            None => (vec![Content::text("done")], StopReason::Stop),
            Some(Answer::Never) => std::future::pending().await,
            Some(Answer::Fails) => {
                return Err(ocean_protocol::Error::ProviderError {
                    status: 400,
                    body: "no".into(),
                })
            }
            Some(Answer::Calls(calls)) => {
                let calls = (1..).zip(calls).map(|(number, call)| Content::ToolCall {
                    id: format!("call-{number}"),
                    name: call.0.into(),
                    arguments: call.1,
                    thought_signature: None,
                });
                (calls.collect(), StopReason::ToolUse)
            }
        };
        let message = AssistantMessage {
            content,
            api: "fake".into(),
            provider: "fake".into(),
            model: ocean_runtime::FAKE_TOOL_MODEL.into(),
            usage: Default::default(),
            stop_reason: reason,
            error_message: None,
            native_run: None,
            timestamp: 0,
        };
        let done = AssistantMessageEvent::Done { reason, message };
        Ok(Box::pin(tokio_stream::iter([Ok(done)])))
    }
}

/// A daemon with one chat, whose jobs are only rows.
struct Fixture {
    state: AppState,
    model: Arc<Model>,
    chat: SessionId,
    dispatcher: JoinHandle<()>,
    dir: tempfile::TempDir,
    _env: TestEnvRestore,
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

impl Fixture {
    async fn new() -> Self {
        let guard = process_env_guard_async().await;
        let env = TestEnvRestore::capture(ENV);
        let dir = tempfile::tempdir().unwrap();
        let model = Arc::default();
        let (state, dispatcher) = daemon(&dir, &model).await;
        Self {
            state,
            model,
            chat: SessionId::new_v4(),
            dispatcher,
            dir,
            _env: env,
            _guard: guard,
        }
    }

    /// The next daemon on the same files. The turns of this one stop where they are.
    async fn restart(&mut self) {
        self.dispatcher.abort();
        (self.state, self.dispatcher) = daemon(&self.dir, &self.model).await;
    }

    fn next(&self, answer: Answer) {
        self.model.next.lock().unwrap().push_back(answer);
    }

    /// A turn that somebody sends to the chat, once it has ended.
    async fn say(&self, fields: Value) {
        let mut request = json!({
            "prompt": "go on",
            "cwd": canonical_test_workspace(self.dir.path()),
            "session_id": self.chat,
            "create_if_missing": true,
            "client_type": "tui",
        });
        let fields = fields.as_object().unwrap().clone();
        request.as_object_mut().unwrap().extend(fields);
        let request: AgentTurnRequest = serde_json::from_value(request).unwrap();
        let asked = self.asked();
        let (_, answer) = agent_turn(State(self.state.clone()), request.into()).await;
        assert_eq!(answer.0.status, AgentTurnStatus::Running, "{answer:?}");
        self.asked_again(asked).await;
        self.is_free().await;
    }

    /// The question that the person has to answer.
    async fn question(&self) -> PermissionStatus {
        wait_for("the question", async || {
            let waiting = self.state.permissions.read().await;
            let waiting = waiting.values().next();
            waiting.map(|waiter| waiter.status.clone())
        })
        .await
    }

    async fn answer(&self, question: &PermissionStatus, answer: PermissionDecision) {
        let proof = crate::DecisionProof::Token(None);
        let id = question.permission_id;
        crate::resolve_permission_waiter(&self.state, id, answer, proof, true).await;
    }

    fn asked(&self) -> usize {
        self.model.asked.lock().unwrap().len()
    }

    async fn asked_again(&self, before: usize) {
        wait_for("a request to the model", async || {
            (self.asked() > before).then_some(())
        })
        .await;
    }

    /// The tools that the last request offered.
    fn offered(&self) -> Vec<String> {
        self.model.asked.lock().unwrap().last().unwrap().clone()
    }

    /// All that the session file has, as one text.
    fn saved(&self) -> String {
        let session = self.state.runtime.session_write_for_test(self.chat);
        serde_json::to_string(&session.messages).unwrap()
    }

    async fn is_free(&self) {
        let lease = self.state.runtime.session_operation(self.chat);
        drop(timeout(Duration::from_secs(20), lease).await.unwrap());
    }

    async fn store<T: Send + 'static>(
        &self,
        work: impl FnOnce(&ocean_store::SessionMessageStore) -> Result<T, ocean_store::RoomStoreError>
            + Send
            + 'static,
    ) -> T {
        self.state.session_messages.with_store(work).await.unwrap()
    }

    /// A job of the chat, which knows that it runs in the background.
    async fn job(&self) -> RequestId {
        let job = Job {
            number: 0,
            id: RequestId::new_v4(),
            session: self.chat,
            turn: RequestId::nil(),
            call: "call".into(),
            message: None,
            device: None,
            command: "make".into(),
            folder: "/project".into(),
            state: JobState::Running,
            exit: None,
            started_ms: 0,
            finished_ms: None,
            background: false,
            wait: None,
        };
        let id = job.id;
        self.store(move |store| {
            store.create_job(&job, 64)?;
            store.detach_job(id)?;
            store.told_about_jobs(RequestId::nil(), &[], &[id], 0)
        })
        .await;
        id
    }

    /// It has ended long enough ago for the chat to be woken now.
    async fn end(&self, job: RequestId) {
        let end = JobEnd {
            state: JobState::Ended,
            exit: Some(0),
            finished_ms: Utc::now().timestamp_millis(),
            message_state: SessionMessageState::Done,
            reason: None,
            result: json!({ "text": format!("Job {job}, `make`, ended: exit 0.\nbuilt") })
                .to_string(),
        };
        self.store(move |store| store.finish_job(job, &end, 0))
            .await;
        self.look();
    }

    /// Let the dispatcher look at the table.
    fn look(&self) {
        self.state.session_messages.continued(self.chat);
    }

    /// End a job, and wait until the chat has gone on for it.
    async fn wake(&self) {
        let asked = self.asked();
        self.end(self.job().await).await;
        self.asked_again(asked).await;
        self.is_free().await;
    }

    /// End a job for which the chat is not woken.
    async fn does_not_wake(&self) {
        let asked = self.asked();
        self.end(self.job().await).await;
        self.rests().await;
        assert_eq!(self.asked(), asked);
    }

    /// Wait until no wake is planned.
    async fn rests(&self) {
        wait_for("the end of all wakes", async || {
            let due = self.store(|store| store.due(i64::MAX)).await;
            due.wakes.is_empty().then_some(())
        })
        .await;
        self.is_free().await;
    }

    async fn row(&self, job: RequestId) -> SessionMessage {
        self.store(move |store| store.get(job)).await.unwrap()
    }

    /// The turn that runs now.
    async fn turn(&self) -> (RequestId, bool) {
        let requests = self.state.requests.read().await;
        let mut running = requests.values().map(|request| &request.status);
        let running = running
            .find(|request| !request.state.is_terminal())
            .unwrap();
        (running.request_id, running.wake)
    }
}

async fn daemon(dir: &tempfile::TempDir, model: &Arc<Model>) -> (AppState, JoinHandle<()>) {
    let mut state = isolated_room_fixture_state(dir);
    std::env::set_var("OCEAN_YOLO", "0");
    std::env::set_var("OCEAN_LONGHOUSE_PREPARE", "0");
    std::env::set_var("OCEAN_AGENTS_DIR", dir.path().join("agents"));
    let runtime = Arc::get_mut(&mut state.runtime).expect("runtime not yet shared");
    runtime.set_test_turn_provider(model.clone());
    runtime.set_model(ocean_runtime::FAKE_TOOL_MODEL).unwrap();
    runtime.interrupt_unfinished_turns();
    let place = place(dir.path().join("jobs"));
    let path = dir.path().join("messages.db");
    let shutdown = state.shutdown.clone();
    let opened = SessionMessages::open(&path, &state.runtime, Some(place), shutdown).await;
    let (messages, owed) = opened.unwrap();
    assert!(owed.continuations.is_empty(), "a wake is not continued");
    state.session_messages = messages;
    let dispatcher = tokio::spawn(message_dispatcher::run(state.clone()));
    (state, dispatcher)
}

async fn wait_for<T>(what: &str, ask: impl AsyncFn() -> Option<T>) -> T {
    let answer = async {
        loop {
            if let Some(answer) = ask().await {
                return answer;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let answer = timeout(Duration::from_secs(20), answer).await;
    answer.unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

#[tokio::test]
async fn a_chat_goes_on_when_its_jobs_have_ended_and_says_that_nobody_wrote() {
    let fixture = Fixture::new().await;
    fixture.say(json!({ "prompt": "build it" })).await;
    let jobs = [fixture.job().await, fixture.job().await];
    let left = fixture.job().await;
    // Both have ended when the dispatcher looks.
    fixture.dispatcher.abort();
    for job in jobs {
        fixture.end(job).await;
    }
    tokio::spawn(message_dispatcher::run(fixture.state.clone()));
    fixture.asked_again(1).await;
    fixture.is_free().await;
    fixture.rests().await;
    assert_eq!(fixture.asked(), 2, "both share a turn");

    let saved = fixture.saved();
    for job in jobs {
        assert_eq!(saved.matches(&format!("id=\\\"{job}\\\"")).count(), 1);
        assert_eq!(fixture.row(job).await.reply.as_deref(), Some("seen"));
    }
    assert!(
        saved.contains("Still running in the background: 1."),
        "{saved}"
    );
    assert_eq!(fixture.row(left).await.reply, None);

    let detail = fixture.state.runtime.session_detail(fixture.chat).unwrap();
    let message = detail
        .transcript
        .iter()
        .rev()
        .find(|row| row.role == "user");
    let why = wake::why(&message.unwrap().text).unwrap();
    let ended = |job| format!("Job {job}, `make`, ended: exit 0.");
    assert_eq!(why, jobs.map(ended).join(" "));
    assert_eq!(detail.client_type.as_deref(), Some("tui"));
    let turn = detail.durable_turn.unwrap();
    assert_eq!(turn.origin.as_deref(), Some(ocean_core::TURN_ORIGIN_WAKE));
    let config = fixture
        .state
        .runtime
        .session_model_config_optional(fixture.chat);
    assert_eq!(config.unwrap().unwrap().title.as_deref(), Some("build it"));

    let (events, _) = fixture.state.agent_events.subscribe_with_full_replay();
    let told: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.event {
            AgentTurnEvent::Extension {
                extension, payload, ..
            } if extension == wake::EVENT => Some(payload.clone()),
            _ => None,
        })
        .collect();
    let expected = json!({
        "session_id": fixture.chat, "turn_id": turn.request_id, "why": why,
    });
    assert_eq!(told, [expected]);
}

/// Who only names himself like a wake is none.
#[tokio::test]
async fn a_name_makes_no_wake() {
    let fixture = Fixture::new().await;
    fixture.say(json!({})).await;
    fixture.say(json!({ "client_type": CLIENT })).await;
    let detail = fixture.state.runtime.session_detail(fixture.chat).unwrap();
    assert_eq!(detail.durable_turn.unwrap().origin, None);
}

#[tokio::test]
async fn only_the_chat_of_a_person_who_sees_it_goes_on_by_itself() {
    for client in ["factory", "cli", "agentsworld-thread", "acp-zed"] {
        let fixture = Fixture::new().await;
        fixture.say(json!({ "client_type": client })).await;
        fixture.does_not_wake().await;
    }
    let mut fixture = Fixture::new().await;
    fixture.chat = SessionId::new_v4();
    fixture.does_not_wake().await;
}

/// A wake asks like any turn, and Stop ends it like any turn. After that nothing
/// starts by itself, until the person writes again.
#[tokio::test]
async fn a_wake_waits_for_the_person_and_ends_with_his_stop() {
    let fixture = Fixture::new().await;
    fixture.say(json!({})).await;
    let file = fixture.dir.path().join("file");
    let write = json!({ "path": file, "content": "x" });
    fixture.next(call("write", write));
    let job = fixture.job().await;
    fixture.end(job).await;
    fixture.question().await;
    let listed = crate::running::running(State(fixture.state.clone())).await;
    let listed = listed.unwrap().0;
    let text = &listed["needs_you"][0]["text"];
    assert_eq!(*text, "Ocean woke this chat. It asks to use `write`.");
    assert_eq!(listed["running"][0]["wake"], true);

    let (turn, is_wake) = fixture.turn().await;
    assert!(is_wake);
    let _ = crate::cancel_request(State(fixture.state.clone()), axum::extract::Path(turn)).await;
    fixture.is_free().await;
    let ended = fixture.state.requests.read().await[&turn].status.state;
    assert_eq!(ended, RequestState::Cancelled);
    assert!(!file.exists());

    fixture.does_not_wake().await;
    // What came meanwhile is there when the person comes back.
    fixture.say(json!({})).await;
    let saved = fixture.saved();
    assert_eq!(saved.matches("kind=\\\"job\\\"").count(), 2, "{saved}");
    fixture.wake().await;
}

/// Stop on an idle chat, as `/stop` in the terminal sends it.
#[tokio::test]
async fn a_chat_that_was_stopped_at_rest_is_not_woken() {
    let fixture = Fixture::new().await;
    fixture.say(json!({})).await;
    let stop = ocean_store::StopMessages::SessionWithJobs(fixture.chat);
    assert!(fixture.state.session_messages.try_stop(stop).await);
    fixture.does_not_wake().await;
}

#[tokio::test]
async fn a_chat_does_not_go_on_for_ever_without_a_word_from_the_person() {
    let fixture = Fixture::new().await;
    fixture.say(json!({})).await;
    for _ in 0..MOST_IN_A_ROW {
        assert!(!fixture.saved().contains("times in a row"));
        fixture.wake().await;
    }
    assert!(fixture.saved().contains("times in a row"));
    fixture.does_not_wake().await;
    fixture.say(json!({})).await;
    fixture.wake().await;
}

#[tokio::test]
async fn a_wake_that_no_model_answered_is_tried_again_and_brings_nothing_twice() {
    let fixture = Fixture::new().await;
    fixture.say(json!({})).await;
    fixture.next(Answer::Fails);
    let job = fixture.job().await;
    let begin = Utc::now().timestamp_millis();
    fixture.end(job).await;
    fixture.asked_again(1).await;
    fixture.is_free().await;
    assert_eq!(fixture.row(job).await.reply.as_deref(), Some("owed"));
    let due = fixture.store(|store| store.due(0)).await;
    assert!(due.next_ms.unwrap() >= begin + 60_000, "{due:?}");
    assert_eq!(fixture.asked(), 2);

    // A minute later. The chat has the result already.
    let chat = fixture.chat;
    let minute = Utc::now().timestamp_millis() + 120_000;
    let turn = WakeTurn {
        id: RequestId::new_v4(),
        task: None,
        hears_jobs: true,
    };
    let wake = fixture
        .store(move |store| store.begin_wake(chat, turn, minute))
        .await;
    let text = message(&wake.unwrap(), false);
    assert!(text.contains("got no answer"), "{text}");
    fixture.say(json!({ "prompt": text })).await;
    assert_eq!(fixture.saved().matches("kind=\\\"job\\\"").count(), 1);
    assert_eq!(fixture.row(job).await.reply.as_deref(), Some("seen"));
    fixture.rests().await;
}

/// Also when the model had answered and was at work: the turn itself is not continued.
#[tokio::test]
async fn a_wake_that_a_crash_cut_off_is_followed_by_another_one() {
    for answered in [false, true] {
        let mut fixture = Fixture::new().await;
        fixture.say(json!({})).await;
        if answered {
            fixture.next(call("read", json!({ "path": "/nowhere" })));
        }
        fixture.next(Answer::Never);
        let job = fixture.job().await;
        fixture.end(job).await;
        fixture.asked_again(1 + usize::from(answered)).await;
        let reply = if answered { "seen" } else { "owed" };
        assert_eq!(fixture.row(job).await.reply.as_deref(), Some(reply));

        let asked = fixture.asked();
        fixture.restart().await;
        fixture.asked_again(asked).await;
        fixture.rests().await;
        assert_eq!(fixture.asked(), asked + 1);
        let saved = fixture.saved();
        assert_eq!(saved.matches("kind=\\\"job\\\"").count(), 1, "{saved}");
        assert_eq!(saved.matches(wake::MARKER).count(), 2, "{saved}");
        assert!(saved.contains("check what is already done"), "{saved}");
        assert!(!saved.contains(ocean_core::CONTINUATION_MARKER));
        assert_eq!(fixture.row(job).await.reply.as_deref(), Some("seen"));
    }
}

/// Ocean ended after it had planned the next try and before the turn began.
#[tokio::test]
async fn a_wake_that_never_began_does_not_wait_for_the_next_try() {
    let mut fixture = Fixture::new().await;
    fixture.say(json!({})).await;
    fixture.dispatcher.abort();
    let job = fixture.job().await;
    fixture.end(job).await;
    let (chat, now) = (fixture.chat, Utc::now().timestamp_millis());
    let turn = WakeTurn {
        id: RequestId::new_v4(),
        task: None,
        hears_jobs: true,
    };
    let begun = fixture.store(move |store| store.begin_wake(chat, turn, now));
    assert!(begun.await.is_some());

    fixture.restart().await;
    fixture.asked_again(1).await;
    fixture.rests().await;
    assert_eq!(fixture.row(job).await.reply.as_deref(), Some("seen"));
}

/// Shutdown ends its last turns like a Stop, but nobody asked for it.
#[tokio::test]
async fn a_wake_that_a_shutdown_cut_off_is_followed_by_another_one() {
    let mut fixture = Fixture::new().await;
    fixture.say(json!({})).await;
    fixture.next(call("read", json!({ "path": "/nowhere" })));
    fixture.next(Answer::Never);
    let job = fixture.job().await;
    fixture.end(job).await;
    fixture.asked_again(2).await;
    fixture.state.shutdown.cancel();
    let (turn, _) = fixture.turn().await;
    fixture.state.requests.read().await[&turn].cancel.cancel();
    fixture.is_free().await;
    // Nothing begins any more.
    fixture.end(fixture.job().await).await;
    assert_eq!(fixture.asked(), 3);

    fixture.restart().await;
    fixture.asked_again(3).await;
    fixture.rests().await;
    let saved = fixture.saved();
    assert_eq!(saved.matches("kind=\\\"job\\\"").count(), 2, "{saved}");
}

#[tokio::test]
async fn a_wake_thinks_as_much_as_the_turn_before() {
    let fixture = Fixture::new().await;
    let high = json!({ "thinking_level": "high" });
    for fields in [high, json!({})] {
        fixture.say(fields).await;
        fixture.wake().await;
        fixture.wake().await;
    }
    let thought = fixture.model.thought.lock().unwrap();
    let (asked, others) = thought.split_at(3);
    assert_eq!(asked, [Some(ThinkingLevel::High); 3]);
    assert_ne!(others[0], Some(ThinkingLevel::High));
    assert_eq!(others, [others[0]; 3]);
}

/// The web app names its model with every turn and leaves that of the chat as it was.
#[tokio::test]
async fn a_wake_runs_on_the_model_of_the_turn_before() {
    const CLAUDE: &str = "anthropic/claude-opus-5-6";
    const GPT: &str = "openai/gpt-5.5-pro";
    let mut fixture = Fixture::new().await;
    std::env::set_var("ANTHROPIC_API_KEY", "synthetic");
    std::env::set_var("OPENAI_API_KEY", "synthetic");
    fixture.state.runtime.set_model(CLAUDE).unwrap();
    // With a title, or a small model is asked for one.
    let web = |model: Option<&str>| json!({ "client_type": "surface-web", "model_id": model, "title": "work" });
    for (first, second) in [(None, GPT), (Some(GPT), CLAUDE)] {
        fixture.chat = SessionId::new_v4();
        fixture.say(web(first)).await;
        fixture.say(web(Some(second))).await;
        fixture.wake().await;
        fixture.wake().await;
        let ran_on = std::mem::take(&mut *fixture.model.ran_on.lock().unwrap());
        assert_eq!(ran_on, [first.unwrap_or(CLAUDE), second, second, second]);
    }

    // The chat is on GPT, and its last turn chose the other one. A later pin wins.
    let (provider, model) = GPT.split_once('/').unwrap();
    let pinned =
        fixture
            .state
            .runtime
            .set_session_model(fixture.chat, model.into(), provider.into());
    pinned.await.unwrap().unwrap();
    fixture.wake().await;
    assert_eq!(*fixture.model.ran_on.lock().unwrap(), [GPT]);
}

/// The last turn failed because nobody has its model. The chat's own one is still there.
#[tokio::test]
async fn a_wake_does_not_ask_for_a_model_that_is_not_there() {
    let fixture = Fixture::new().await;
    fixture.say(json!({})).await;
    let request = json!({
        "prompt": "go on", "cwd": canonical_test_workspace(fixture.dir.path()),
        "session_id": fixture.chat, "client_type": "tui", "model_id": "nobody/has-this",
    });
    let request: AgentTurnRequest = serde_json::from_value(request).unwrap();
    let (_, answer) = agent_turn(State(fixture.state.clone()), request.into()).await;
    assert_eq!(answer.0.status, AgentTurnStatus::Running, "{answer:?}");
    fixture.is_free().await;
    let detail = fixture.state.runtime.session_detail(fixture.chat).unwrap();
    assert_eq!(detail.last_turn_status.as_deref(), Some("failed"));
    let named = detail.durable_turn.unwrap().model;
    assert_eq!(named.as_deref(), Some("nobody/has-this"));
    assert_eq!(fixture.asked(), 1);
    fixture.wake().await;
    fixture.rests().await;
    assert_eq!(fixture.asked(), 2);
}

/// Taking back what the last turn changed leaves its helpers and jobs at work, but the
/// chat does nothing by itself. The next message brings what they left, with its name.
#[tokio::test]
async fn a_chat_rests_after_an_undo() {
    let fixture = Fixture::new().await;
    fixture.say(json!({})).await;
    let (before, after) = (fixture.job().await, fixture.job().await);
    fixture.dispatcher.abort();
    fixture.end(before).await;
    fixture.state.session_messages.rest(fixture.chat).await;
    tokio::spawn(message_dispatcher::run(fixture.state.clone()));
    fixture.end(after).await;
    fixture.rests().await;
    assert_eq!(fixture.asked(), 1);
    assert_eq!(fixture.row(after).await.cancel_ms, None);

    fixture.say(json!({})).await;
    let saved = fixture.saved();
    assert_eq!(
        saved.matches("`make`, ended: exit 0.").count(),
        2,
        "{saved}"
    );
    assert!(!saved.contains(wake::MARKER), "{saved}");
    // Somebody has written again.
    fixture.wake().await;
}

/// It has the tools of the agent, and no others. When that is gone, or has no jobs, the
/// chat waits for the person.
#[tokio::test]
async fn a_chat_that_ran_as_an_agent_wakes_as_that_agent() {
    let fixture = Fixture::new().await;
    let agents = fixture.dir.path().join("agents");
    let tools = |tools: &str| {
        let config = format!("tools = [{tools}]\n");
        write_agent_fixture(&agents, "narrow", &config, None);
    };
    tools("\"read\", \"jobs\"");
    let agent = json!({ "agent": "narrow", "require_named_agent": true });
    fixture.say(agent.clone()).await;
    let before = fixture.offered();
    assert!(before.contains(&"read".into()) && !before.contains(&"bash".into()));
    fixture.wake().await;
    assert_eq!(fixture.offered(), before);

    tools("\"read\"");
    fixture.does_not_wake().await;
    std::fs::remove_dir_all(agents.join("narrow")).unwrap();
    fixture.does_not_wake().await;
}

/// The model waits, its turn is over with that, and the chat goes on once it has happened.
#[tokio::test]
async fn a_chat_that_waits_ends_its_turn_and_goes_on_when_it_has_happened() {
    let fixture = Fixture::new().await;
    let file = fixture.dir.path().join("done");
    let wait = || call("wait_for", json!({ "what": "file", "target": file }));
    fixture.next(wait());
    fixture.say(json!({})).await;
    assert_eq!(fixture.asked(), 1, "nobody asks the model again");
    assert!(fixture.offered().iter().any(|tool| tool == "wait_for"));
    let saved = fixture.saved();
    assert!(saved.contains("Job 1 waits for this"), "{saved}");
    std::fs::write(&file, "").unwrap();
    fixture.asked_again(1).await;
    fixture.is_free().await;
    let saved = fixture.saved();
    assert_eq!(saved.matches("kind=\\\"job\\\"").count(), 1, "{saved}");
    assert!(saved.contains("Nobody wrote this message"), "{saved}");
    fixture.rests().await;
    assert_eq!(fixture.asked(), 2);

    // It has happened already, so the turn goes on.
    fixture.next(wait());
    fixture.say(json!({})).await;
    assert_eq!(fixture.asked(), 4);
}

/// The second one is not started. The model hears of that at once, and not when the first
/// one is over.
#[tokio::test]
async fn a_chat_can_wait_for_two_things_at_once() {
    let fixture = Fixture::new().await;
    let wait = |file: &str| {
        let file = fixture.dir.path().join(file);
        ("wait_for", json!({ "what": "file", "target": file }))
    };
    fixture.next(Answer::Calls(vec![wait("first"), wait("second")]));
    fixture.next(Answer::Calls(vec![wait("second")]));
    fixture.say(json!({})).await;
    assert_eq!(fixture.asked(), 2);
    assert_eq!(fixture.saved().matches("not started: ").count(), 1);
    let running = fixture.store(|store| store.running_jobs()).await;
    assert_eq!(running.len(), 2);
    std::fs::write(fixture.dir.path().join("second"), "").unwrap();
    fixture.asked_again(2).await;
    fixture.is_free().await;
    let saved = fixture.saved();
    assert!(
        saved.contains("/second`, ended: the file is there"),
        "{saved}"
    );
}

/// The wait can take days, so the model reads first what became of its other calls.
#[tokio::test]
async fn a_turn_does_not_end_for_a_wait_before_the_model_read_its_other_calls() {
    let fixture = Fixture::new().await;
    let never = fixture.dir.path().join("never");
    let wait = || ("wait_for", json!({ "what": "file", "target": never }));
    let fails = || ("read", json!({ "path": "/nowhere" }));
    let file = fixture.dir.path().join("file");
    let denied = || ("write", json!({ "path": file, "content": "x" }));
    let refused = || ("wait_for", json!({ "target": never }));
    let steps = [
        ("fails", vec![fails(), wait()]),
        ("denied before", vec![denied(), wait()]),
        ("denied after", vec![wait(), denied()]),
        ("refused", vec![wait(), refused()]),
    ];
    for (waits, (case, calls)) in (1..).zip(steps) {
        let asks = calls.iter().any(|(name, _)| *name == "write");
        let asked = fixture.asked();
        fixture.next(Answer::Calls(calls));
        let answer = async {
            if asks {
                let question = fixture.question().await;
                assert_eq!(question.tool, "write");
                let no = PermissionDecision::Deny { reason: None };
                fixture.answer(&question, no).await;
            }
        };
        tokio::join!(fixture.say(json!({})), answer);
        assert_eq!(fixture.asked(), asked + 2, "{case}");
        let running = fixture.store(|store| store.running_jobs()).await;
        assert_eq!(running.len(), waits, "{case}");
    }
    assert!(!file.exists());
}

/// No chat has `web_fetch`, so a wait must not read an address without a question either.
#[tokio::test]
async fn a_chat_asks_before_it_waits_for_an_address() {
    let hits = Arc::new(AtomicUsize::new(0));
    let page = {
        let hits = hits.clone();
        move || async move {
            hits.fetch_add(1, SeqCst);
            "version 2"
        }
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/", listener.local_addr().unwrap());
    let app = Router::new().route("/", get(page));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let url = || json!({ "what": "url", "target": address, "pattern": "^version" });

    let fixture = Fixture::new().await;
    for client in ["tui", "acp-zed", "surface-web", "surface-mobile"] {
        for is_allowed in [false, true] {
            hits.store(0, SeqCst);
            fixture.next(call("wait_for", url()));
            let answer = async {
                let question = fixture.question().await;
                assert_eq!(question.tool, "wait_for url");
                assert_eq!(hits.load(SeqCst), 0, "{client}");
                let answer = match is_allowed {
                    true => PermissionDecision::Allow,
                    false => PermissionDecision::Deny { reason: None },
                };
                fixture.answer(&question, answer).await;
            };
            tokio::join!(fixture.say(json!({ "client_type": client })), answer);
            let offered = fixture.offered();
            assert!(offered.contains(&"wait_for".into()), "{client}");
            assert!(!offered.contains(&"web_fetch".into()), "{client}");
            assert_eq!(hits.load(SeqCst) > 0, is_allowed, "{client}");
        }
    }
    let read = "the page has such a line (after ";
    assert_eq!(fixture.saved().matches(read).count(), 4);

    // An agent whose limits have no `web_fetch` cannot wait for it at all.
    hits.store(0, SeqCst);
    let agents = fixture.dir.path().join("agents");
    let config = "capabilities = ['read', 'jobs', 'wait_for']\n";
    write_agent_fixture(&agents, "narrow", config, None);
    let mut fixture = fixture;
    fixture.chat = SessionId::new_v4();
    fixture.next(call("wait_for", url()));
    fixture.say(json!({ "agent": "narrow" })).await;
    assert_eq!(fixture.offered(), ["jobs", "read", "wait_for"]);
    let saved = fixture.saved();
    assert!(saved.contains("this chat cannot wait for that"), "{saved}");
    assert_eq!(hits.load(SeqCst), 0);
}

/// Neither a chat in Zed nor the last wake in a row may end its turn for a wait.
#[tokio::test]
async fn a_turn_that_no_wake_would_follow_is_held() {
    for client in ["acp-zed", "tui"] {
        let fixture = Fixture::new().await;
        fixture.say(json!({ "client_type": client })).await;
        let asked = fixture.asked();
        let time = json!({ "what": "time", "limit_secs": 1 });
        if client == "tui" {
            for _ in 1..MOST_IN_A_ROW {
                fixture.wake().await;
            }
            fixture.next(call("wait_for", time));
            let asked = fixture.asked();
            fixture.end(fixture.job().await).await;
            fixture.asked_again(asked + 1).await;
        } else {
            fixture.next(call("wait_for", time));
            fixture.say(json!({ "client_type": client })).await;
            fixture.asked_again(asked + 1).await;
        }
        fixture.is_free().await;
        let saved = fixture.saved();
        assert!(saved.contains("the time is over (after 1 s)"), "{saved}");
    }
}

/// A program takes the end of a turn for the end of its work.
#[tokio::test]
async fn only_the_chats_of_people_can_wait() {
    for client in ["factory", "cli", "agentsworld-thread", "leo-voice"] {
        let fixture = Fixture::new().await;
        fixture.say(json!({ "client_type": client })).await;
        let offered = fixture.offered();
        assert!(!offered.is_empty() && !offered.contains(&"wait_for".into()));
    }
}
