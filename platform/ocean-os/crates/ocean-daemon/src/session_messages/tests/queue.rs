//! Queued messages, deadlines and stops, with the dispatcher that acts on them.

use std::sync::atomic::Ordering;

use ocean_agent_sdk::ProjectCommandIntent;
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Content, StopReason,
};
use tokio::sync::Semaphore;

use super::*;
use crate::{message_dispatcher, provider_wait, turn_limiter::TurnLimiter};

/// A model that answers once for each permit, and notes the tools it was offered.
struct Model {
    answers: Semaphore,
    offered: Mutex<Vec<Vec<String>>>,
}

#[async_trait::async_trait]
impl ocean_protocol::Provider for Model {
    async fn stream(
        &self,
        _: &ocean_protocol::Model,
        context: &ocean_protocol::Context,
        _: &ocean_protocol::StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let mut tools: Vec<_> = context.tools.iter().map(|tool| tool.name.clone()).collect();
        tools.sort();
        lock(&self.offered).push(tools);
        self.answers.acquire().await.unwrap().forget();
        let message = AssistantMessage {
            content: vec![Content::text("done")],
            api: "fake".into(),
            provider: "fake".into(),
            model: ocean_runtime::FAKE_TOOL_MODEL.into(),
            usage: Default::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            native_run: None,
            timestamp: 0,
        };
        let done = AssistantMessageEvent::Done {
            reason: StopReason::Stop,
            message,
        };
        Ok(Box::pin(tokio_stream::iter([Ok(done)])))
    }
}

/// How many answers the model gives without being asked to wait.
const ALL: usize = 1_000;

impl Fixture {
    /// Give this daemon a model that answers so many times.
    fn model(&mut self, answers: usize) -> Arc<Model> {
        let model = Arc::new(Model {
            answers: Semaphore::new(answers),
            offered: Mutex::default(),
        });
        let runtime = Arc::get_mut(&mut self.state.runtime).expect("runtime not yet shared");
        runtime.set_test_turn_provider(model.clone());
        runtime.set_model(ocean_runtime::FAKE_TOOL_MODEL).unwrap();
        model
    }

    fn dispatch(&self) {
        tokio::spawn(message_dispatcher::run(self.state.clone()));
    }

    /// Work for a session that is made for it if there is none.
    fn task(&self, to_session: Uuid, prompt: &str) -> NewTask {
        let body = json!({
            "prompt": prompt,
            "cwd": canonical_test_workspace(self.dir.path()),
            "create_if_missing": true,
            "client_type": "test",
        });
        NewTask {
            id: AgentTurnId::new_v4(),
            to_session: AgentSessionId(to_session),
            sender: None,
            deadline_ms: None,
            not_before_ms: None,
            device: None,
            tools: None,
            about: None,
            request: serde_json::from_value(body).unwrap(),
        }
    }

    /// The same, sent by the turn of this message.
    async fn task_of(&self, parent: Uuid, to_session: Uuid) -> NewTask {
        let parent = self.row(parent).await.unwrap();
        let sender = Sender {
            session_id: parent.to_session.unwrap(),
            turn_id: parent.turn_id,
            message_id: AgentTurnId(parent.id),
            own: None,
        };
        NewTask {
            sender: Some(sender),
            ..self.task(to_session, "beneath")
        }
    }

    async fn enqueue(&self, task: NewTask) -> Uuid {
        let id = task.id.0;
        let messages = &self.state.session_messages;
        messages.enqueue(task, &self.state.runtime).await.unwrap();
        id
    }

    async fn state_of(&self, id: Uuid) -> (SessionMessageState, Option<String>) {
        let row = self.row(id).await.unwrap();
        (row.state, row.reason)
    }

    async fn has_started(&self, id: Uuid) {
        let started = async || {
            let message = self.message(id).await;
            (message["state"] == "running").then_some(())
        };
        wait_for(started).await;
    }

    /// The final row once callers see it. A queued one is not final.
    async fn over(&self, id: Uuid) -> SessionMessage {
        wait_for(async || {
            let message = self.message(id).await;
            let open = ["queued", "running", "waiting"].map(|state| json!(state));
            (!open.contains(&message["state"])).then_some(())
        })
        .await;
        self.row(id).await.unwrap()
    }

    /// How often the dispatcher has looked at the table.
    fn looks(&self) -> usize {
        self.state.session_messages.looks.load(Ordering::Relaxed)
    }

    /// Wait until the dispatcher sleeps for half a second. One that wakes itself never does.
    async fn falls_asleep(&self) {
        wait_for(async || (self.looks() > 0).then_some(())).await;
        // On a busy computer the end of a turn can wake it late.
        for _ in 0..40 {
            let looks = self.looks();
            tokio::time::sleep(Duration::from_millis(500)).await;
            if self.looks() == looks {
                return;
            }
        }
        panic!("the dispatcher never sleeps");
    }

    async fn post_cancel(&self, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let request = Request::post(path).header("content-type", "application/json");
        let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
        send(self.state.clone(), request.body(body).unwrap()).await
    }

    fn prompts(&self, session: Uuid) -> Vec<String> {
        let detail = self.state.runtime.session_detail(session).unwrap();
        let sent = detail
            .transcript
            .into_iter()
            .filter(|row| row.role == "user");
        sent.map(|row| row.text).collect()
    }
}

const STOPPED: (SessionMessageState, &str) = (SessionMessageState::Cancelled, CANCELLED);
const LATE: (SessionMessageState, &str) = (SessionMessageState::Failed, SessionMessage::DEADLINE);

fn ended_as(row: &SessionMessage) -> (SessionMessageState, &str) {
    (row.state, row.reason.as_deref().unwrap_or_default())
}

fn in_ms(ms: i64) -> Option<i64> {
    Some(Utc::now().timestamp_millis() + ms)
}

#[tokio::test]
async fn queued_messages_of_a_session_run_in_order_also_after_a_restart() {
    let mut fixture = Fixture::new().await;
    let session = Uuid::new_v4();
    let mut ids = Vec::new();
    for prompt in ["one", "two", "three"] {
        ids.push(fixture.enqueue(fixture.task(session, prompt)).await);
    }
    let seen = fixture.message(ids[2]).await;
    assert_eq!(
        (&seen["state"], &seen["started_ms"]),
        (&json!("queued"), &Value::Null)
    );

    let owed = fixture.restart().await;
    assert!(owed.messages.is_empty(), "nothing of them was cut off");
    let model = fixture.model(0);
    fixture.dispatch();
    fixture.has_started(ids[0]).await;
    let held = fixture.hold(&fixture.message(ids[1]).await).await;
    let queued = (SessionMessageState::Queued, None);
    assert_eq!(fixture.state_of(ids[1]).await, queued);
    model.answers.add_permits(1);
    assert_eq!(answered(held).await["state"], "running");
    model.answers.add_permits(ALL);

    let mut last_end = 0;
    for id in &ids {
        let row = fixture.over(*id).await;
        assert_eq!(row.state, SessionMessageState::Done, "{row:?}");
        assert_eq!((row.turn_id, row.attempt, row.body), (*id, 1, None));
        assert!(row.started_ms.unwrap() >= last_end, "one at a time");
        last_end = row.finished_ms.unwrap();
    }
    assert_eq!(fixture.prompts(session), ["one", "two", "three"]);
    assert_eq!(fixture.turns_started(), 3);
    fixture.falls_asleep().await;
}

/// The words of a chat that stays on its owner's computers go along with its work.
#[tokio::test]
async fn work_of_a_chat_that_stays_here_does_not_go_elsewhere() {
    let mut fixture = Fixture::new().await;
    let model = fixture.model(1);
    fixture.dispatch();
    let marked = Uuid::new_v4();
    let first = fixture.enqueue(fixture.task(marked, "secret")).await;
    fixture.over(first).await;
    let here = ("qwen4:35b".into(), "ollama".into());
    let runtime = &fixture.state.runtime;
    let chosen = runtime.set_session_model(marked, here.0, here.1).await;
    assert!(chosen.unwrap().is_some() && runtime.stays_local(marked));

    let parent = fixture.enqueue(fixture.task(Uuid::new_v4(), "work")).await;
    fixture.has_started(parent).await;
    let mut helper = fixture.task_of(parent, Uuid::new_v4()).await;
    helper.sender.as_mut().unwrap().session_id = marked;
    let helper = fixture.enqueue(helper).await;
    let row = fixture.over(helper).await;
    let refused = (SessionMessageState::Failed, "local_only");
    assert_eq!(ended_as(&row), refused, "{row:?}");

    // The same work of a chat without the mark.
    let other = fixture.task_of(parent, Uuid::new_v4()).await;
    let other = fixture.enqueue(other).await;
    model.answers.add_permits(ALL);
    assert_eq!(fixture.over(other).await.state, SessionMessageState::Done);
}

#[tokio::test]
async fn a_message_waits_for_whatever_has_its_session() {
    let mut fixture = Fixture::new().await;
    fixture.model(ALL);
    let (session, other) = (Uuid::new_v4(), Uuid::new_v4());
    // Not a turn, such as a person who compacts the chat.
    let lease = fixture
        .state
        .runtime
        .try_session_operation(session)
        .unwrap();
    let waits = fixture.enqueue(fixture.task(session, "waits")).await;
    fixture.dispatch();
    fixture.falls_asleep().await;
    // It holds up no other session.
    let runs = fixture.enqueue(fixture.task(other, "runs")).await;
    assert_eq!(fixture.over(runs).await.state, SessionMessageState::Done);
    let queued = (SessionMessageState::Queued, None);
    assert_eq!(fixture.state_of(waits).await, queued);
    drop(lease);
    assert_eq!(fixture.over(waits).await.state, SessionMessageState::Done);
}

#[tokio::test]
async fn queued_messages_leave_turn_slots_to_people() {
    let mut fixture = Fixture::new().await;
    fixture.model(ALL);
    fixture.state.turn_limiter = TurnLimiter::new(2);
    let limiter = fixture.state.turn_limiter.clone();
    let program = limiter.try_acquire_for(false).unwrap();
    let id = fixture.enqueue(fixture.task(Uuid::new_v4(), "waits")).await;
    fixture.dispatch();
    fixture.falls_asleep().await;
    assert_eq!(fixture.turns_started(), 0);
    let _person = limiter.try_acquire_for(true).unwrap();
    drop(program);
    assert_eq!(fixture.over(id).await.state, SessionMessageState::Done);
}

#[tokio::test]
async fn a_message_that_can_never_start_fails_with_the_reason() {
    let mut fixture = Fixture::new().await;
    fixture.model(ALL);
    let session = Uuid::new_v4();
    let mut agent = fixture.task(session, "agent");
    agent.request.agent = Some("nobody".into());
    let mut model = fixture.task(session, "model");
    model.request.model_id = Some("no-such-model".into());
    let mut device = fixture.task(session, "device");
    device.device = Some("gone".into());
    let mut missing = fixture.task(session, "missing");
    missing.request.create_if_missing = false;
    let mut ids = Vec::new();
    for task in [agent, model, device, missing] {
        ids.push(fixture.enqueue(task).await);
    }
    let last = fixture.enqueue(fixture.task(session, "last")).await;
    fixture.dispatch();
    for (id, reason) in ids.iter().zip([
        "named_agent_unavailable",
        "model_unavailable",
        "device_not_connected",
        TURN_ADMISSION_FAILED,
    ]) {
        let row = fixture.over(*id).await;
        assert_eq!(ended_as(&row), (SessionMessageState::Failed, reason));
        let message = fixture.message(*id).await;
        let error = message["result"]["error"].as_str().unwrap();
        assert!(error.starts_with(reason), "{message}");
    }
    assert_eq!(fixture.over(last).await.state, SessionMessageState::Done);
    assert_eq!(fixture.prompts(session), ["last"]);
}

#[tokio::test]
async fn a_message_starts_no_sooner_than_it_may() {
    let mut fixture = Fixture::new().await;
    fixture.model(ALL);
    let (session, other) = (Uuid::new_v4(), Uuid::new_v4());
    let mut later = fixture.task(session, "later");
    later.not_before_ms = in_ms(1_500);
    let not_before = later.not_before_ms.unwrap();
    let later = fixture.enqueue(later).await;
    let behind = fixture.enqueue(fixture.task(session, "behind")).await;
    fixture.dispatch();
    let now = fixture.enqueue(fixture.task(other, "now")).await;
    fixture.over(now).await;
    let queued = (SessionMessageState::Queued, None);
    assert_eq!(fixture.state_of(later).await, queued);
    assert_eq!(fixture.state_of(behind).await, queued, "it keeps its place");
    fixture.over(behind).await;
    let row = fixture.over(later).await;
    assert!(row.started_ms.unwrap() >= not_before);
    assert_eq!(fixture.prompts(session), ["later", "behind"]);
}

#[tokio::test]
async fn a_saved_tool_list_holds_for_the_first_turn_and_after_a_restart() {
    let mut fixture = Fixture::new().await;
    let agents = fixture.dir.path().join("agents");
    let list = |tools: &str| write_agent_fixture(&agents, "helper", tools, None);
    list("tools = ['read', 'write', 'bash']");
    let task = |fixture: &Fixture| {
        let mut task = fixture.task(Uuid::new_v4(), "work");
        task.tools = Some(vec!["read".into(), "write".into()]);
        task.request.agent = Some("helper".into());
        task.request.on_restart = Some(OnRestart::Resume);
        task
    };
    let queued = fixture.enqueue(task(&fixture)).await;
    // This one is cut off once its row says that it runs.
    let cut_off = fixture.enqueue(task(&fixture)).await;
    let messages = &fixture.state.session_messages;
    let runtime = &fixture.state.runtime;
    let claimed = messages.claim_due(AgentTurnId(cut_off), runtime).await;
    let (_, claim) = claimed.unwrap().unwrap();
    std::mem::forget(fixture.record(&claim, &fixture.admitted(Uuid::nil())).await);
    drop(claim);

    let owed = fixture.restart().await;
    assert_eq!(owed.messages, [AgentTurnId(cut_off)]);
    let model = fixture.model(ALL);
    take_up(fixture.state.clone(), owed).await;
    fixture.dispatch();
    for (id, attempt) in [(queued, 1), (cut_off, 2)] {
        let row = fixture.over(id).await;
        assert_eq!(
            (row.state, row.attempt),
            (SessionMessageState::Done, attempt)
        );
    }
    assert_eq!(
        *lock(&model.offered),
        [["read", "write"], ["read", "write"]]
    );

    // What the agent has lost since is lost.
    list("tools = ['read', 'bash']");
    let narrowed = fixture.enqueue(task(&fixture)).await;
    assert_eq!(
        fixture.over(narrowed).await.state,
        SessionMessageState::Done
    );
    assert_eq!(lock(&model.offered)[2], ["read"]);
    // With nothing left the turn does not run at all.
    list("tools = ['bash']");
    let empty = fixture.enqueue(task(&fixture)).await;
    assert_eq!(fixture.over(empty).await.state, SessionMessageState::Failed);
    assert_eq!(lock(&model.offered).len(), 3);
}

#[tokio::test]
async fn a_queued_command_that_was_cut_off_does_not_begin_again() {
    let mut fixture = Fixture::new().await;
    let root = canonical_test_workspace(fixture.dir.path());
    let folder = std::path::Path::new(&root);
    let commands = folder.join(".claude/commands");
    std::fs::create_dir(folder.join(".git")).unwrap();
    std::fs::create_dir_all(&commands).unwrap();
    std::fs::write(commands.join("review.md"), "Review $ARGUMENTS.").unwrap();
    let trusted = format!("[[project_compatibility]]\nroot = {root:?}\nsources = ['claude']\n");
    std::fs::write(folder.join("ocean.toml"), trusted).unwrap();
    let model = fixture.model(0);
    let session = Uuid::new_v4();
    let mut task = fixture.task(session, "/review the door");
    task.request.on_restart = Some(OnRestart::Resume);
    task.request.project_command = Some(ProjectCommandIntent {
        root,
        name: "/review".into(),
        arguments: "the door".into(),
    });
    let id = fixture.enqueue(task).await;
    fixture.dispatch();
    wait_for(async || (!lock(&model.offered).is_empty()).then_some(())).await;

    let owed = fixture.restart().await;
    assert_eq!(owed.messages, [AgentTurnId(id)]);
    fixture.model(ALL);
    take_up(fixture.state.clone(), owed).await;
    let row = fixture.over(id).await;
    assert_eq!((row.state, row.attempt), (SessionMessageState::Done, 2));
    let prompts = fixture.prompts(session);
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert_eq!(prompts[0], "Review the door.");
    assert!(prompts[1].starts_with(CONTINUATION_MARKER), "{prompts:?}");
}

#[tokio::test]
async fn no_caller_can_set_the_tool_list() {
    let mut fixture = Fixture::new().await;
    let model = fixture.model(ALL);
    let id = Uuid::new_v4();
    let body = with(fixture.body(id), json!({"tools": ["read"]}));
    let (status, _) = fixture.post(&body).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    fixture.ended_row(id).await;
    assert!(lock(&model.offered)[0].len() > 1);
}

#[tokio::test]
async fn a_queued_turn_has_nobody_to_ask() {
    let mut fixture = Fixture::new().await;
    fixture.need_permission();
    let session = Uuid::new_v4();
    let id = fixture.enqueue(fixture.task(session, "write it")).await;
    fixture.dispatch();
    assert_eq!(fixture.over(id).await.state, SessionMessageState::Done);
    let detail = fixture.state.runtime.session_detail(session).unwrap();
    let messages = json!(detail.messages).to_string();
    assert!(messages.contains("nobody can give it"), "{messages}");
}

#[tokio::test]
async fn sixteen_messages_wait_for_one_session_and_no_more() {
    let fixture = Fixture::new().await;
    let session = Uuid::new_v4();
    let messages = &fixture.state.session_messages;
    let runtime = &fixture.state.runtime;
    let first = fixture.enqueue(fixture.task(session, "first")).await;
    for _ in 1..16 {
        fixture.enqueue(fixture.task(session, "more")).await;
    }
    let refused = messages
        .enqueue(fixture.task(session, "full"), runtime)
        .await;
    assert_eq!(refused, Err(RECEIVER_FULL));
    // Nothing is sent by a message that is over either.
    let mut late = fixture.task_of(first, Uuid::new_v4()).await;
    late.request.decision_token = Some("a-secret".into());
    fixture
        .post_cancel(&format!("/v1/messages/{first}/cancel"), None)
        .await;
    assert_eq!(messages.enqueue(late, runtime).await, Err(PARENT_ENDED));
    let mut last = fixture.task(session, "last");
    last.request.decision_token = Some("a-secret".into());
    fixture.enqueue(last).await;
    fixture.stores_none_of(&["a-secret"]);
}

#[tokio::test]
async fn a_deadline_ends_what_waits_and_what_runs() {
    let mut fixture = Fixture::new().await;
    fixture.model(0);
    let mut waiting = Vec::new();
    for _ in 0..2 {
        let mut task = fixture.task(Uuid::new_v4(), "slow");
        task.deadline_ms = in_ms(3_000);
        waiting.push(task);
    }
    let [runs, waits] = <[NewTask; 2]>::try_from(waiting).ok().unwrap();
    let deadline = waits.deadline_ms.unwrap();
    let busy = waits.to_session.0;
    let _lease = fixture.state.runtime.try_session_operation(busy).unwrap();
    let (runs, waits) = (fixture.enqueue(runs).await, fixture.enqueue(waits).await);
    fixture.dispatch();
    fixture.has_started(runs).await;
    let beneath = fixture.enqueue(fixture.task_of(runs, busy).await).await;
    for id in [runs, waits] {
        let row = fixture.over(id).await;
        assert_eq!(ended_as(&row), LATE);
        assert!(row.finished_ms.unwrap() >= deadline);
    }
    assert_eq!(fixture.message(runs).await["result"]["error"], "deadline");
    assert_eq!(ended_as(&fixture.over(beneath).await), STOPPED);
    fixture.falls_asleep().await;
}

#[tokio::test]
async fn a_deadline_that_passed_while_the_daemon_was_down_counts() {
    let mut fixture = Fixture::new().await;
    // One had started and could be resumed, and one had not.
    let running = Uuid::new_v4();
    let body = fixture.resumable(running);
    fixture.crash_before_the_session(&body).await;
    let queued = fixture.enqueue(fixture.task(Uuid::new_v4(), "late")).await;
    fixture.sql("UPDATE session_messages SET deadline_ms = 1");
    let owed = fixture.restart().await;
    assert!(owed.messages.is_empty());
    for id in [running, queued] {
        assert_eq!(ended_as(&fixture.row(id).await.unwrap()), LATE);
    }
}

/// A message that runs, with one that runs beneath it and one that waits beneath
/// that.
async fn chain(fixture: &Fixture) -> [Uuid; 3] {
    let top = fixture.enqueue(fixture.task(Uuid::new_v4(), "top")).await;
    fixture.has_started(top).await;
    let middle = fixture
        .enqueue(fixture.task_of(top, Uuid::new_v4()).await)
        .await;
    fixture.has_started(middle).await;
    let session = fixture.row(middle).await.unwrap().to_session.unwrap();
    let bottom = fixture
        .enqueue(fixture.task_of(middle, session).await)
        .await;
    let row = fixture.row(bottom).await.unwrap();
    assert_eq!((row.origin, row.depth), (top, 2));
    [top, middle, bottom]
}

#[tokio::test]
async fn a_cancel_reaches_everything_beneath_and_can_be_repeated() {
    let mut fixture = Fixture::new().await;
    fixture.model(0);
    fixture.dispatch();
    let [top, middle, bottom] = chain(&fixture).await;
    let other = fixture.enqueue(fixture.task(Uuid::new_v4(), "other")).await;
    fixture.has_started(other).await;
    let path = format!("/v1/messages/{top}/cancel");
    let held = fixture.hold(&fixture.message(bottom).await).await;
    let (status, answer) = fixture.post_cancel(&path, None).await;
    assert_eq!((status, &answer["id"]), (StatusCode::OK, &json!(top)));
    assert!(answer["cancel_ms"].is_i64(), "{answer}");
    assert_eq!(answered(held).await["state"], "cancelled");
    for id in [top, middle, bottom] {
        assert_eq!(ended_as(&fixture.over(id).await), STOPPED);
    }
    assert_eq!(fixture.message(other).await["state"], "running");

    let row = fixture.row(top).await;
    let message = fixture.message(top).await;
    let again = fixture.post_cancel(&path, None).await;
    assert_eq!(again, (StatusCode::OK, message));
    assert_eq!(fixture.row(top).await, row);
    let unknown = format!("/v1/messages/{}/cancel", Uuid::new_v4());
    let (status, _) = fixture.post_cancel(&unknown, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    fixture.falls_asleep().await;
}

#[tokio::test]
async fn a_cancel_after_a_restart_reaches_everything_beneath() {
    let mut fixture = Fixture::new().await;
    fixture.model(0);
    fixture.dispatch();
    let ids = chain(&fixture).await;
    // As if nothing of it had a turn when the daemon stopped.
    for (id, state) in [(ids[0], "waiting"), (ids[1], "queued")] {
        fixture.sql(&format!(
            "UPDATE session_messages SET state = '{state}' WHERE id = '{id}'"
        ));
    }
    let owed = fixture.restart().await;
    assert!(owed.messages.is_empty());
    let path = format!("/v1/messages/{}/cancel", ids[0]);
    let (status, answer) = fixture.post_cancel(&path, None).await;
    assert_eq!(
        (status, &answer["state"]),
        (StatusCode::OK, &json!("cancelled"))
    );
    for id in ids {
        assert_eq!(ended_as(&fixture.row(id).await.unwrap()), STOPPED);
    }
}

#[tokio::test]
async fn what_a_restart_interrupts_takes_everything_beneath_along() {
    let mut fixture = Fixture::new().await;
    fixture.model(0);
    fixture.dispatch();
    let [top, middle, bottom] = chain(&fixture).await;
    let owed = fixture.restart().await;
    assert!(owed.messages.is_empty());
    let interrupted = (SessionMessageState::Interrupted, DAEMON_RESTARTED);
    assert_eq!(ended_as(&fixture.row(top).await.unwrap()), interrupted);
    for id in [middle, bottom] {
        assert_eq!(ended_as(&fixture.row(id).await.unwrap()), STOPPED);
    }
}

#[tokio::test]
async fn stopping_a_session_stops_what_it_has_running_or_waiting() {
    for with_turn in [true, false] {
        let mut fixture = Fixture::new().await;
        fixture.model(0);
        fixture.dispatch();
        let session = Uuid::new_v4();
        let first = fixture.enqueue(fixture.task(session, "first")).await;
        fixture.has_started(first).await;
        let task = fixture.task_of(first, Uuid::new_v4()).await;
        let beneath = fixture.enqueue(task).await;
        fixture.has_started(beneath).await;
        assert_eq!(fixture.cancel(first).await["state"], "cancelling");
        for id in [first, beneath] {
            assert_eq!(ended_as(&fixture.over(id).await), STOPPED);
        }

        // The session has a task whose turn is over and whose helpers go on.
        let open = fixture.enqueue(fixture.task(Uuid::new_v4(), "open")).await;
        fixture.has_started(open).await;
        let task = fixture.task_of(open, Uuid::new_v4()).await;
        let helper = fixture.enqueue(task).await;
        fixture.has_started(helper).await;
        let id = Uuid::new_v4();
        fixture.sql(&format!(
            "UPDATE session_messages SET parent_id = '{id}' WHERE id = '{open}'"
        ));
        let mut waiting = unfinished(id, session, None);
        waiting.state = SessionMessageState::Waiting;
        let messages = &fixture.state.session_messages;
        let insert = messages.with_store(move |store| store.insert(&waiting));
        insert.await.unwrap();
        let queued = fixture.enqueue(fixture.task(session, "queued")).await;

        if with_turn {
            // A person's own turn has no row. Stop is for the session all the same.
            let body = json!({"message_id": null, "session_id": session});
            let (status, turn) = fixture.post(&with(fixture.body(id), body)).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{turn:?}");
            let answer = fixture.cancel(turn.turn_id.0).await;
            assert_eq!(answer["state"], "cancelling", "{answer}");
        } else {
            let body = json!({"session_id": session});
            let answer = fixture
                .post_cancel("/v1/messages/cancel", Some(body.clone()))
                .await;
            assert_eq!(answer.0, StatusCode::OK);
            let stopped = answer.1["messages"].as_array().unwrap();
            assert_eq!(stopped.len(), 3, "{stopped:?}");
            let again = fixture.post_cancel("/v1/messages/cancel", Some(body)).await;
            assert_eq!(again.1, json!({"ok": true, "messages": []}));
        }
        for id in [id, open, helper] {
            assert_eq!(ended_as(&fixture.over(id).await), STOPPED);
        }
        // What waits for the session is not its own, and goes on.
        fixture.has_started(queued).await;
    }
}

#[tokio::test]
async fn a_late_cancel_does_not_reach_the_next_turn_of_the_session() {
    let mut fixture = Fixture::new().await;
    let model = fixture.model(1);
    let session = Uuid::new_v4();
    let body = json!({"message_id": null, "session_id": session, "create_if_missing": true});
    let (status, first) = fixture.post(&with(fixture.body(session), body)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{first:?}");
    drop(fixture.state.runtime.session_operation(session).await);
    fixture.dispatch();
    let next = fixture.enqueue(fixture.task(session, "next")).await;
    fixture.has_started(next).await;
    assert_eq!(fixture.cancel(first.turn_id.0).await["ok"], false);
    fixture.falls_asleep().await;
    model.answers.add_permits(ALL);
    assert_eq!(fixture.over(next).await.state, SessionMessageState::Done);
}

#[tokio::test]
async fn a_table_that_cannot_be_written_holds_messages_up_and_loses_none() {
    let mut fixture = Fixture::new().await;
    fixture.model(ALL);
    let id = fixture.enqueue(fixture.task(Uuid::new_v4(), "waits")).await;
    fixture.sql(
        "CREATE TRIGGER block BEFORE UPDATE ON session_messages
         BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
    );
    fixture.dispatch();
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(fixture.looks() < 10, "it tries again at once");
    assert_eq!(fixture.turns_started(), 0);
    let queued = (SessionMessageState::Queued, None);
    assert_eq!(fixture.state_of(id).await, queued);
    fixture.sql("DROP TRIGGER block;");
    assert_eq!(fixture.over(id).await.state, SessionMessageState::Done);
}

#[tokio::test]
async fn a_chat_goes_on_with_its_own_turn_before_a_queued_message() {
    let mut fixture = Fixture::new().await;
    let session = fixture.session(Uuid::new_v4(), None);
    let id = fixture.enqueue(fixture.task(session, "queued")).await;
    let owed = fixture.restart().await;
    assert_eq!(owed.continuations.len(), 1);
    fixture.model(ALL);
    fixture.dispatch();
    fixture.falls_asleep().await;
    let queued = (SessionMessageState::Queued, None);
    assert_eq!(fixture.state_of(id).await, queued);
    take_up(fixture.state.clone(), owed).await;
    assert_eq!(fixture.over(id).await.state, SessionMessageState::Done);
    let prompts = fixture.prompts(session);
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert!(prompts[0].starts_with(CONTINUATION_MARKER) && prompts[1] == "queued");
}

/// A person takes a turn back as it ends, while a message is queued for the chat. The
/// undo goes first: the message starts only once the undo is over.
#[tokio::test]
async fn an_undo_goes_before_the_next_queued_message_of_the_chat() {
    let mut fixture = Fixture::new().await;
    fixture.model(ALL);
    let session = fixture.session(Uuid::new_v4(), None);
    let before = fixture.turns_started();
    let turn = fixture.state.runtime.session_operation(session).await;
    let id = fixture.enqueue(fixture.task(session, "queued")).await;
    fixture.dispatch();
    fixture.falls_asleep().await;
    // The person asks as the turn ends, and the undo runs under the chat's lease.
    let messages = Arc::clone(&fixture.state.session_messages);
    let pending = messages.undo_pending(session);
    drop(turn);
    fixture.falls_asleep().await;
    let undo = fixture.state.runtime.session_operation(session).await;
    fixture.falls_asleep().await;
    assert_eq!(
        fixture.turns_started(),
        before,
        "it ran on what the person takes back"
    );
    let queued = (SessionMessageState::Queued, None);
    assert_eq!(fixture.state_of(id).await, queued);
    // Only now does the queue go on.
    drop(undo);
    drop(pending);
    assert_eq!(fixture.over(id).await.state, SessionMessageState::Done);
    assert_eq!(fixture.turns_started(), before + 1);
    assert_eq!(fixture.prompts(session).last(), Some(&"queued".to_string()));
}

#[tokio::test]
async fn a_daemon_on_a_copy_of_the_table_runs_nothing() {
    let mut fixture = Fixture::new().await;
    fixture.model(ALL);
    let id = fixture.enqueue(fixture.task(Uuid::new_v4(), "work")).await;
    fixture.sql("UPDATE session_messages SET body = replace(body, '\"config_dir\":\"', '\"config_dir\":\"/copy')");
    fixture.dispatch();
    let row = fixture.over(id).await;
    let unknown = (SessionMessageState::Interrupted, UNKNOWN_OUTCOME);
    assert_eq!(ended_as(&row), unknown);
    assert_eq!(fixture.turns_started(), 0);
}

impl Fixture {
    /// A chat whose last turn stopped at a limit. Its message goes on at this time.
    async fn waiting(&self, turn: Uuid, until: Option<i64>, device: Option<&str>) -> Uuid {
        let session = self.session(turn, Some("provider_rejected"));
        let now = Utc::now().timestamp_millis();
        let mut body = self.saved(&json!({
            "session_id": session,
            "prompt": "ping",
            "cwd": canonical_test_workspace(self.dir.path()),
            "client_type": "tui",
        }));
        body["device"] = json!(device);
        body["wait"] = json!({
            "routes": [{ "provider": "glm", "model": "glm-5.4", "until": until.unwrap() / 1000 }],
            "since_ms": now, "began_ms": now, "at_least_ms": 0, "refusals": 0, "restarted": false,
        });
        let row = SessionMessage {
            state: SessionMessageState::Waiting,
            not_before_ms: until,
            started_ms: Some(now),
            body: Some(body.to_string()),
            ..SessionMessage::new(turn, Some(session), now)
        };
        let messages = &self.state.session_messages;
        assert!(messages.wait_for_provider(row, None).await);
        session
    }

    /// The sessions whose turns have started, in order.
    fn started(&self) -> Vec<Uuid> {
        let (events, _) = self.state.agent_events.subscribe_with_full_replay();
        let started = events.iter().filter_map(|event| match &event.event {
            AgentTurnEvent::TurnStarted { session_id, .. } => Some(session_id.0),
            _ => None,
        });
        started.collect()
    }

    /// The result of a helper has come for this chat, which is to be woken for it now.
    fn owe(&self, chat: Uuid) {
        self.sql(&format!(
            "INSERT INTO session_messages
                 (id, body_hash, from_label, state, turn_id, created_ms, finished_ms, result,
                  from_session, origin, reply, reply_after_ms)
             VALUES ('{0}', '', '', 'done', '{0}', 1, 1, '{{}}', '{chat}', '{0}', 'owed', 1)",
            Uuid::new_v4()
        ));
    }

    /// What the clients of the chat were told, in order.
    fn told(&self) -> Vec<Value> {
        let (events, _) = self.state.agent_events.subscribe_with_full_replay();
        let waiting = events.iter().filter_map(|event| match &event.event {
            AgentTurnEvent::Extension {
                extension, payload, ..
            } if extension == "ocean.turn_waiting" => Some(payload["waiting"].clone()),
            _ => None,
        });
        waiting.collect()
    }
}

#[tokio::test]
async fn a_message_that_waited_runs_at_its_time_and_a_restart_may_resume_it() {
    let mut fixture = Fixture::new().await;
    let model = fixture.model(0);
    let id = Uuid::new_v4();
    let until = in_ms(1500);
    let session = fixture.waiting(id, until, None).await;
    // It came with a deadline of its own, which holds for its next turn.
    let deadline = in_ms(3_600_000);
    fixture.sql(&format!(
        "UPDATE session_messages SET body = json_set(body, '$.wait.deadline_ms', {})",
        deadline.unwrap()
    ));
    fixture.dispatch();
    fixture.has_started(id).await;
    assert!(Utc::now().timestamp_millis() >= until.unwrap());
    wait_for(async || (fixture.told().len() == 2).then_some(())).await;
    let told = fixture.told();
    assert_eq!(told[0]["message"], json!(id));
    assert_eq!(told[0]["until_ms"], json!(until));
    assert_eq!(told[1], Value::Null);
    let row = fixture.row(id).await.unwrap();
    assert!(row.body.is_some(), "a person wrote it");
    assert_eq!(row.deadline_ms, deadline);

    // The daemon stops in the middle of that turn.
    drop(model);
    let owed = fixture.restart().await;
    assert_eq!(owed.messages, [AgentTurnId(id)]);
    fixture.model(ALL);
    take_up(fixture.state.clone(), owed).await;
    let row = fixture.over(id).await;
    assert_eq!((row.state, row.attempt), (SessionMessageState::Done, 3));
    let prompts = fixture.prompts(session);
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert!(prompts[0] == "ping" && prompts[1].starts_with(CONTINUATION_MARKER));
}

/// Programs fill what they may have of the daemon, and a person's chat still goes on.
#[tokio::test]
async fn a_chat_of_a_person_goes_on_in_a_slot_of_people() {
    let mut fixture = Fixture::new().await;
    fixture.state.turn_limiter = TurnLimiter::new(2);
    fixture.model(ALL);
    let program = fixture.state.turn_limiter.try_acquire_for(false).unwrap();
    let (unproven, proven) = (Uuid::new_v4(), Uuid::new_v4());
    for id in [unproven, proven] {
        fixture.waiting(id, in_ms(-1000), None).await;
    }
    fixture.sql(&format!(
        "UPDATE session_messages SET body = json_set(body, '$.wait.for_person', json('true'))
         WHERE id = '{proven}'"
    ));
    fixture.dispatch();
    let done = SessionMessageState::Done;
    assert_eq!(fixture.over(proven).await.state, done);
    let waits = fixture.state_of(unproven).await.0;
    assert_eq!(waits, SessionMessageState::Waiting);
    drop(program);
    assert_eq!(fixture.over(unproven).await.state, done);
}

/// Each has one turn, although the chat that waited is owed a result as well. Without a
/// person who is known to wait, all of them leave the slots of people alone.
#[tokio::test]
async fn what_waited_goes_first_then_a_wake_and_then_new_work() {
    let mut fixture = Fixture::new().await;
    let model = fixture.model(1);
    let id = Uuid::new_v4();
    let body = json!({ "client_type": "tui", "title": "work" });
    let (_, answer) = fixture.post(&with(fixture.body(id), body)).await;
    let woken = answer.session_id.0;
    fixture.ended_row(id).await;

    fixture.state.turn_limiter = TurnLimiter::new(2);
    let program = fixture.state.turn_limiter.try_acquire_for(false).unwrap();
    let queued = Uuid::new_v4();
    fixture.enqueue(fixture.task(queued, "new work")).await;
    fixture.owe(woken);
    let waited = fixture.waiting(Uuid::new_v4(), in_ms(-1000), None).await;
    fixture.owe(waited);
    fixture.dispatch();
    fixture.falls_asleep().await;
    assert_eq!(fixture.started(), [woken]);

    drop(program);
    let order = [woken, waited, woken, queued];
    for turns in 2..=order.len() {
        wait_for(async || (fixture.started().len() >= turns).then_some(())).await;
        assert_eq!(fixture.started(), order[..turns]);
        model.answers.add_permits(1);
    }
    fixture.falls_asleep().await;
    assert_eq!(fixture.started(), order);
}

/// What the first turn waited for is no business of the later ones.
#[test]
fn later_turns_have_all_of_a_task_but_its_text_and_its_wait() {
    let saved = json!({
        "config_dir": "/c", "device": "phone", "tools": ["read"], "helper": true,
        "about": "look", "local_only": true,
        "wait": {
            "routes": [], "since_ms": 1, "began_ms": 1, "at_least_ms": 0, "refusals": 0,
            "restarted": false,
        },
        "request": {
            "prompt": "look", "cwd": "/w", "agent": "reader", "model_id": "glm/glm-5.4",
            "exact_model": true, "thinking_level": "high", "max_turns": 7, "guidance": ["be brief"],
        },
    });
    let first = SavedRequest::read(Some(&saved.to_string())).unwrap();
    let json = |saved: &SavedRequest| serde_json::from_str::<Value>(&saved.json()).unwrap();
    let mut expected = json(&first);
    assert!(!expected["wait"].is_null() && expected["local_only"] == true);
    expected.as_object_mut().unwrap().remove("wait");
    expected["request"]["prompt"] = json!("");
    assert_eq!(json(&first.for_later_turns()), expected);
}

/// A person's chat is due and at work, and programs have all their slots. A look that
/// takes a slot and gives it back would wake the next one, without end.
#[tokio::test]
async fn the_dispatcher_sleeps_while_a_chat_and_a_slot_are_taken() {
    let mut fixture = Fixture::new().await;
    fixture.state.turn_limiter = TurnLimiter::new(2);
    fixture.model(ALL);
    let program = fixture.state.turn_limiter.try_acquire_for(false).unwrap();
    let (persons, other) = (Uuid::new_v4(), Uuid::new_v4());
    let chat = fixture.waiting(persons, in_ms(-1000), None).await;
    fixture.waiting(other, in_ms(-1000), None).await;
    fixture.sql(&format!(
        "UPDATE session_messages SET body = json_set(body, '$.wait.for_person', json('true'))
         WHERE id = '{persons}'"
    ));
    let at_work = fixture.state.runtime.try_session_operation(chat).unwrap();
    fixture.dispatch();
    fixture.falls_asleep().await;
    drop(at_work);
    let done = SessionMessageState::Done;
    assert_eq!(fixture.over(persons).await.state, done);
    drop(program);
    assert_eq!(fixture.over(other).await.state, done);
}

/// One chat goes on, the person gives another one up, and the time of the third ran out
/// while no daemon was there.
#[cfg(unix)]
#[tokio::test]
async fn the_hooks_hear_once_how_a_chat_ended_that_waited() {
    let mut fixture = Fixture::new().await;
    let file = fixture.dir.path().join("told");
    let settings = format!(
        "[[hooks.TurnEnd]]\ncommand = '/bin/sh'\nargs = ['-c', 'printf \"%s\\n\" \"$(cat)\" >> {}']\n",
        file.display()
    );
    let toml = fixture.state.runtime.config_dir().join("ocean.toml");
    std::fs::write(toml, settings).unwrap();
    let [first, second, third] = [(); 3].map(|()| Uuid::new_v4());
    let goes_on = fixture.waiting(first, in_ms(1000), None).await;
    let given_up = fixture.waiting(second, in_ms(3_600_000), None).await;
    let late = fixture.waiting(third, in_ms(-1000), None).await;
    fixture.sql(&format!(
        "UPDATE session_messages SET deadline_ms = 1 WHERE id = '{third}'"
    ));
    fixture.restart().await;
    fixture.model(ALL);
    fixture.dispatch();
    wait_for(async || (fixture.told().len() == 2).then_some(())).await;
    let cancel = format!("/v1/requests/{second}/cancel");
    fixture.post_cancel(&cancel, None).await;
    fixture.over(first).await;

    let told = async || {
        let told = std::fs::read_to_string(&file).unwrap_or_default();
        // A line still being written does not parse yet; the next poll reads it whole.
        let told = told.lines().filter_map(|line| {
            let told: Value = serde_json::from_str(line).ok()?;
            Some((told["session_id"].clone(), told["outcome"].clone()))
        });
        let mut told: Vec<_> = told.collect();
        let order = [goes_on, given_up, late].map(|session| json!(session));
        told.sort_by_key(|(session, _)| order.iter().position(|it| it == session));
        (told.len() >= 3).then_some(told)
    };
    wait_for(async || told().await.map(drop)).await;
    fixture.falls_asleep().await;
    let ends = [
        (goes_on, "completed"),
        (given_up, "cancelled"),
        (late, "failed"),
    ];
    let ends = ends.map(|(session, outcome)| (json!(session), json!(outcome)));
    assert_eq!(told().await.unwrap(), ends);
}

/// The clients heard of the wait when the turn ended, and the dispatcher never saw it.
#[tokio::test]
async fn clients_hear_that_a_wait_is_over_that_ended_at_once() {
    let mut fixture = Fixture::new().await;
    fixture.model(ALL);
    let id = Uuid::new_v4();
    let session = fixture.waiting(id, in_ms(3_600_000), None).await;
    let shown = provider_wait::shown(&fixture.row(id).await.unwrap()).unwrap();
    provider_wait::begun(&fixture.state, session, shown);
    let cancel = format!("/v1/requests/{id}/cancel");
    fixture.post_cancel(&cancel, None).await;
    fixture.dispatch();
    assert_eq!(ended_as(&fixture.over(id).await), STOPPED);
    wait_for(async || (fixture.told().len() == 2).then_some(())).await;
    let told = fixture.told();
    assert_eq!(told[0]["message"], json!(id));
    assert_eq!(told[1], Value::Null);
}

/// A turn that begins has read its request, so a change comes too late and says so.
#[tokio::test]
async fn a_wait_cannot_be_changed_while_its_turn_begins() {
    let mut fixture = Fixture::new().await;
    fixture.model(ALL);
    let id = Uuid::new_v4();
    fixture.waiting(id, in_ms(-1000), None).await;
    let messages = &fixture.state.session_messages;
    let claimed = messages.claim_due(AgentTurnId(id), &fixture.state.runtime);
    let claimed = claimed.await.unwrap().expect("its time has come");
    let start = Request::post(format!("/v1/requests/{id}/start"))
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let mut start = tokio::spawn(send(fixture.state.clone(), start));
    let early = tokio::time::timeout(Duration::from_millis(300), &mut start).await;
    assert!(early.is_err(), "it was changed meanwhile");
    let went_on = messages.with_store(move |store| store.go_on(id, Uuid::new_v4(), true, None, 1));
    assert!(went_on.await.unwrap());
    drop(claimed);
    let (status, answer) = start.await.unwrap();
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    assert_eq!(answer["error"], "not_waiting");
}

/// An older Ocean knows nothing of the wait, and lets the chat go on beside it.
#[tokio::test]
async fn a_message_whose_chat_went_on_without_it_does_not_run() {
    let mut fixture = Fixture::new().await;
    fixture.model(ALL);
    let id = Uuid::new_v4();
    let session = fixture.waiting(id, in_ms(300), None).await;
    let runtime = &fixture.state.runtime;
    let lease = runtime.try_session_operation(session).unwrap();
    let newer = runtime.record_turn_started_with_lease(&lease, Uuid::new_v4(), "newer");
    newer.unwrap();
    drop(lease);
    fixture.dispatch();
    let row = fixture.over(id).await;
    let replaced = (SessionMessageState::Cancelled, SessionMessage::REPLACED);
    assert_eq!(ended_as(&row), replaced);
    assert_eq!(fixture.turns_started(), 0);
}

/// Admission has given the message its turn, and then the session file could not have it.
#[tokio::test]
async fn a_message_that_cannot_go_on_leaves_what_it_has_sent_alone() {
    let mut fixture = Fixture::new().await;
    fixture.model(ALL);
    let id = Uuid::new_v4();
    let session = fixture.waiting(id, in_ms(-1000), None).await;
    let beneath = NewTask {
        not_before_ms: in_ms(3_600_000),
        ..fixture.task_of(id, Uuid::new_v4()).await
    };
    let beneath = fixture.enqueue(beneath).await;
    let buckets = std::fs::read_dir(fixture.dir.path().join("sessions")).unwrap();
    for bucket in buckets.map(|bucket| bucket.unwrap().path()) {
        if bucket.is_dir() {
            std::fs::create_dir(bucket.join(format!(".{session}.json.tmp"))).unwrap();
        }
    }
    fixture.dispatch();
    fixture.falls_asleep().await;
    let waits = (
        SessionMessageState::Waiting,
        Some(TURN_ADMISSION_FAILED.into()),
    );
    assert_eq!(fixture.state_of(id).await, waits);
    assert_eq!(fixture.row(id).await.unwrap().not_before_ms, None);
    let queued = (SessionMessageState::Queued, None);
    assert_eq!(fixture.state_of(beneath).await, queued);

    // When that has ended too, the message ends as it was refused.
    fixture.cancel(beneath).await;
    let row = fixture.over(id).await;
    let failed = (SessionMessageState::Failed, TURN_ADMISSION_FAILED);
    assert_eq!(ended_as(&row), failed);
}

#[tokio::test]
async fn a_wait_ends_with_its_device_and_a_day_after_its_time() {
    let mut fixture = Fixture::new().await;
    fixture.model(ALL);
    let (gone, late) = (Uuid::new_v4(), Uuid::new_v4());
    fixture.waiting(gone, in_ms(3_600_000), Some("gone")).await;
    fixture.waiting(late, in_ms(-1000), None).await;
    fixture.sql(&format!(
        "UPDATE session_messages SET deadline_ms = 1 WHERE id = '{late}'"
    ));
    fixture.dispatch();
    let row = fixture.over(gone).await;
    let no_device = (SessionMessageState::Failed, "device_not_connected");
    assert_eq!(ended_as(&row), no_device);
    assert_eq!(ended_as(&fixture.over(late).await), LATE);
    assert_eq!(fixture.turns_started(), 0);
}
