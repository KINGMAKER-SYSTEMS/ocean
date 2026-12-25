use axum::{body::Body, http::Request};
use ocean_store::SessionMessageState::{Cancelled, Done, Failed, Running, Waiting};
use tower::ServiceExt;

use super::*;
use crate::{
    app_router,
    cors::BrowserOrigins,
    helpers::tests::{send, wait_for, Answer as Says, Asked, Fixture},
    host_guard::AllowedHosts,
};

const HOUR: i64 = 3_600_000;

fn asks(text: &str) -> (&'static str, Value) {
    (ASK, json!({ "text": text }))
}

fn replies(question: RequestId, text: &str) -> (&'static str, Value) {
    let args = json!({ "reply_to": question, "text": text, "agent": "", "session_id": "" });
    ("session_send", args)
}

/// What the helper `asker` answers: it asks first, and reports once it is woken.
fn helper(asked: &Asked) -> Says {
    match asked.begins(ocean_core::wake::MARKER) {
        true => Says::Says("reported"),
        false => Says::Calls(vec![asks("which one?")]),
    }
}

async fn fixture() -> Fixture {
    let fixture = Fixture::new().await;
    fixture.agent("asker", "tools = ['read', 'session_ask']\n");
    fixture
}

/// The chat has sent `asker`, which waits for an answer. Returns the messages of the
/// chat and of the task, and the question.
async fn asked(fixture: &Fixture, chat: Value) -> (RequestId, RequestId, SessionMessage) {
    fixture.sends(vec![send("asker", "work")], |asked| match asked.helper {
        true => helper(asked),
        false => Says::Says("said"),
    });
    let turn = fixture.say(chat).await;
    let task = fixture.tasks().await.pop().unwrap().id;
    // The wake of the chat is left to the test, which can restart Ocean before it.
    fixture.becomes(task, Waiting).await;
    let question = open(fixture, task).await.expect("a question");
    (turn, task, question)
}

async fn open(fixture: &Fixture, task: RequestId) -> Option<SessionMessage> {
    fixture.store(move |store| store.open_question(task)).await
}

async fn call(fixture: &Fixture, request: Request<Body>) -> (StatusCode, Value) {
    let app = app_router(BrowserOrigins::default(), AllowedHosts::default(), true);
    let answer = app.with_state(fixture.state.clone()).oneshot(request).await;
    let answer = answer.unwrap();
    let status = answer.status();
    let body = axum::body::to_bytes(answer.into_body(), usize::MAX).await;
    let body = serde_json::from_slice(&body.unwrap()).unwrap_or_default();
    (status, body)
}

async fn get(fixture: &Fixture, path: String) -> Value {
    let request = Request::get(path).body(Body::empty()).unwrap();
    let (status, body) = call(fixture, request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn post(fixture: &Fixture, path: String, body: Value) -> (StatusCode, Value) {
    let request = Request::post(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()));
    call(fixture, request.unwrap()).await
}

/// The helper asks, the chat asks the person, who answers two hours later. The helper
/// then finishes the same task, for which it had one hour. A restart at any point loses
/// nothing. The chat itself does not have the tool that its helper has.
#[tokio::test]
async fn a_helper_asks_and_goes_on_with_the_same_task() {
    let mut fixture = fixture().await;
    fixture.agent("narrow", "tools = ['read', 'session_send']\n");
    for restarts in [false, true] {
        fixture.next_chat();
        let agent = json!({ "agent": "narrow", "require_named_agent": true });
        let (turn, task, question) = asked(&fixture, agent.clone()).await;
        let before = fixture.row(task).await;
        assert_eq!(before.reason.as_deref(), Some("question"));
        if restarts {
            fixture.restart("0").await;
        }

        // The chat is woken for it, and leaves the answer to the person.
        let marker = ocean_core::wake::MARKER;
        let is_asked = async || {
            let _ = fixture.is(task, Waiting).await;
            let saved = fixture.saved(fixture.chat);
            saved.contains(marker).then_some(saved)
        };
        let saved = wait_for("the wake of the chat", is_asked).await;
        fixture.is(turn, Waiting).await;
        fixture.is_free(fixture.chat).await;
        let block = format!(
            "<session_message id=\"{}\" kind=\"question\" from=\"asker\" session=\"{}\" task=\"work\">",
            question.id,
            before.to_session.unwrap()
        );
        assert_eq!(saved.matches(&block).count(), 1, "{saved}");
        assert!(saved.contains("which one?") && saved.contains("approves nothing"));
        assert!(saved.contains("Helper asker asks something."), "{saved}");

        fixture.sql(&format!(
            "UPDATE session_messages SET created_ms = created_ms - {two} WHERE id = '{q}';
             UPDATE session_messages SET deadline_ms = deadline_ms - {two} WHERE id = '{task}';",
            two = 2 * HOUR,
            q = question.id,
        ));
        if restarts {
            fixture.restart("0").await;
        }
        let id = question.id;
        fixture.plays(move |asked| match asked.helper {
            true => helper(asked),
            false if asked.begins("the second") => Says::Calls(vec![replies(id, "the second")]),
            false => Says::Says("done"),
        });
        let person = json!({ "prompt": "the second" });
        let person = person.as_object().unwrap().iter();
        let fields = person.chain(agent.as_object().unwrap());
        let fields = fields.map(|(key, value)| (key.clone(), value.clone()));
        fixture.say(Value::Object(fields.collect())).await;
        if restarts {
            fixture.restart("0").await;
        }
        let after = fixture.is(task, Done).await;
        assert!(after.woken && after.result.unwrap().contains("reported"));
        let moved = after.deadline_ms.unwrap() - before.deadline_ms.unwrap();
        assert!((0..60_000).contains(&moved), "{moved}");
        let helped = fixture.saved(before.to_session.unwrap());
        let answer = format!(
            "<session_message id=\"{id}\" kind=\"answer\">\\nthe second\\n</session_message>"
        );
        assert_eq!(helped.matches(&answer).count(), 1, "{helped}");
        assert!(helped.contains("ask with `session_ask`"), "{helped}");
        assert!(!helped.contains(ocean_core::CONTINUATION_MARKER));
        fixture.is(turn, Done).await;
        let saved = fixture.saved(fixture.chat);
        assert_eq!(saved.matches(&block).count(), 1, "{saved}");
        assert_eq!(saved.matches("kind=\"result\"").count(), 1, "{saved}");
        for tools in fixture.helped_with() {
            assert_eq!(tools, ["read", "session_ask"]);
        }
    }
}

/// A program looks for the question itself, and everybody gets the first answer.
#[tokio::test]
async fn a_program_answers_what_its_message_asks() {
    let fixture = fixture().await;
    fixture.plays(helper);
    let id = RequestId::new_v4();
    let program = json!({
        "client_type": "a-program", "message_id": id, "agent": "asker",
        "require_named_agent": true,
    });
    fixture.say(program).await;
    fixture.is(id, Waiting).await;
    let path = format!("/v1/messages/{id}");
    let message = get(&fixture, path.clone()).await;
    assert_eq!(
        (&message["state"], &message["reason"], &message["result"]),
        (&json!("waiting"), &json!("question"), &Value::Null)
    );
    let question = &message["question"];
    assert_eq!(question["text"], "which one?");
    let time = question["until_ms"].as_i64().unwrap() - question["asked_ms"].as_i64().unwrap();
    assert_eq!(time, 24 * HOUR);

    let (state, rev) = (fixture.state.clone(), message["rev"].clone());
    let waits = tokio::spawn(async move {
        let path = format!("/v1/messages/{id}?wait=20&after={}", rev.as_str().unwrap());
        let app = app_router(BrowserOrigins::default(), AllowedHosts::default(), true);
        let request = Request::get(path).body(Body::empty()).unwrap();
        app.with_state(state).oneshot(request).await.unwrap()
    });
    let answers = format!("/v1/messages/{}/answer", question["id"].as_str().unwrap());
    let answer = |text: &str| post(&fixture, answers.clone(), json!({ "text": text }));
    let ((one, first), (other, second)) = tokio::join!(answer("the first"), answer("the second"));
    assert_eq!([one, other], [StatusCode::OK; 2], "{first} {second}");
    assert_eq!(first, second, "two answers at once");
    let (_, again) = answer("no").await;
    assert_eq!(again, first);
    assert_eq!(waits.await.unwrap().status(), StatusCode::OK);

    let row = fixture.is(id, Done).await;
    assert!(row.woken && row.turn_id != id);
    let message = get(&fixture, path.clone()).await;
    assert_eq!(message["question"], Value::Null);
    assert_eq!(message["result"]["text"], "reported\n");
    let saved = fixture.saved(fixture.chat);
    assert!(saved.contains(first["answer"].as_str().unwrap()), "{saved}");

    for (path, body, status) in [
        (
            answers.clone(),
            json!({ "text": " " }),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!("{path}/answer"),
            json!({ "text": "no" }),
            StatusCode::NOT_FOUND,
        ),
    ] {
        assert_eq!(post(&fixture, path, body).await.0, status);
    }
}

/// The turn after the answer keeps what the program asked of the first one, also an agent
/// that only `require_named_agent` refuses.
#[tokio::test]
async fn an_answered_message_goes_on_as_it_began() {
    let fixture = fixture().await;
    fixture.agent(
        "asker",
        "tools = ['read', 'session_ask']\n[[subprocess_capability]]\ncommand = 'unused'\n",
    );
    fixture.plays(helper);
    let id = RequestId::new_v4();
    let program = json!({
        "client_type": "a-program", "message_id": id, "agent": "asker",
        "model_id": ocean_runtime::FAKE_TOOL_MODEL, "exact_model": true, "max_turns": 7,
        "thinking_level": "high", "guidance": ["be brief"], "decision_token": "secret",
    });
    fixture.say(program).await;
    let row = fixture.is(id, Waiting).await;
    let turn = |fixture: &Fixture| {
        let detail = fixture.state.runtime.session_detail(fixture.chat).unwrap();
        detail.durable_turn.unwrap()
    };
    let first = turn(&fixture);
    let settings = SavedRequest::read(row.settings.as_deref()).unwrap().request;
    assert_eq!(
        (settings.prompt.as_str(), settings.max_turns),
        ("", Some(7))
    );
    assert_eq!(settings.client_type.as_deref(), Some("a-program"));
    assert_eq!(settings.decision_token, None);

    let question = open(&fixture, id).await.unwrap().id;
    let path = format!("/v1/messages/{question}/answer");
    post(&fixture, path, json!({ "text": "this one" })).await;
    let row = fixture.is(id, Done).await;
    assert!(row.woken && row.result.unwrap().contains("reported"));
    let second = turn(&fixture);
    assert_eq!(second.origin.as_deref(), Some(ocean_core::TURN_ORIGIN_WAKE));
    assert!(first.exact_model.is_some() && !first.agent_strict);
    assert_eq!(second.exact_model, first.exact_model);
    assert_eq!(second.thinking_level.as_deref(), Some("high"));
    assert_eq!(second.agent_strict, first.agent_strict);
    let saved = fixture.saved(fixture.chat);
    assert_eq!(saved.matches("be brief").count(), 2, "{saved}");
}

/// The bare name of either global model belongs to a provider without a login here. The
/// helper, its answered task, the wake of the chat and the answered message of a program
/// stay with the provider of the turn before them.
#[tokio::test]
async fn whatever_follows_a_turn_stays_with_its_provider() {
    let mut fixture = fixture().await;
    for (key, route) in [
        ("ANTHROPIC_API_KEY", "anthropic/claude-opus-5-6"),
        ("OPENAI_API_KEY", "openai/gpt-5.5-pro"),
    ] {
        std::env::set_var(key, "synthetic");
        fixture.state.runtime.set_model(route).unwrap();
        fixture.next_chat();
        let (turn, task, _) = asked(&fixture, json!({})).await;
        fixture.next_chat();
        fixture.plays(helper);
        let program = RequestId::new_v4();
        let fields = json!({ "client_type": "a-program", "message_id": program, "agent": "asker" });
        fixture.say(fields).await;
        for id in [task, program] {
            let row = fixture.is(id, Waiting).await;
            let settings = SavedRequest::read(row.settings.as_deref()).unwrap();
            assert_eq!(settings.request.model_id.as_deref(), Some(route));
            let question = open(&fixture, id).await.unwrap().id;
            let path = format!("/v1/messages/{question}/answer");
            post(&fixture, path, json!({ "text": "this one" })).await;
        }
        for id in [task, program, turn] {
            let row = fixture.is(id, Done).await;
            assert!(row.woken && row.result.unwrap().contains("reported"));
        }
    }
}

/// The chat becomes his, but the task goes on as that of a helper.
#[tokio::test]
async fn a_person_who_writes_to_a_helper_takes_nothing_from_its_task() {
    let fixture = fixture().await;
    let (turn, task, question) = asked(&fixture, json!({})).await;
    let session = fixture.row(task).await.to_session.unwrap();
    fixture
        .start(json!({ "session_id": session, "prompt": "hello" }))
        .await;
    fixture.is_free(session).await;
    let client = || {
        let detail = fixture.state.runtime.session_detail(session).unwrap();
        detail.client_type
    };
    assert_eq!(client().as_deref(), Some("tui"));

    let path = format!("/v1/messages/{}/answer", question.id);
    post(&fixture, path, json!({ "text": "this one" })).await;
    let after = fixture.is(task, Done).await;
    assert!(after.result.unwrap().contains("reported"));
    assert_eq!(fixture.helped_with(), [["read", "session_ask"]; 2]);
    assert_eq!(client().as_deref(), Some("tui"));
    fixture.is(turn, Done).await;
}

/// Neither a person nor nobody is asked this way.
#[tokio::test]
async fn the_tool_exists_only_in_a_turn_on_somebodys_task() {
    let mut fixture = fixture().await;
    let id = RequestId::new_v4();
    for (fields, has_it) in [
        (json!({ "client_type": "tui", "message_id": id }), false),
        (json!({ "client_type": "a-program" }), false),
        (
            json!({ "client_type": "a-program", "message_id": RequestId::new_v4() }),
            true,
        ),
        (
            json!({ "client_type": "a-program", "message_id": RequestId::new_v4(), "agent": null }),
            false,
        ),
    ] {
        fixture.next_chat();
        let seen = Arc::new(std::sync::Mutex::new(None));
        let script = Arc::clone(&seen);
        fixture.plays(move |asked| {
            *script.lock().unwrap() = Some(asked.tools.iter().any(|tool| tool == ASK));
            Says::Says("done")
        });
        let mut request = json!({ "agent": "asker" });
        request
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        fixture.say(request).await;
        assert_eq!(*seen.lock().unwrap(), Some(has_it), "{fields}");
    }
}

/// One question at a time, and only the session that gave the task answers it.
#[tokio::test]
async fn a_question_goes_up_and_only_there() {
    let mut fixture = fixture().await;
    fixture.agent("asker", "tools = ['read', 'session_ask', 'session_send']\n");
    fixture.sends(vec![send("asker", "work")], |asked| {
        match asked.helper && asked.begins("work") {
            true => Says::Calls(vec![asks("one?"), asks("two?")]),
            false => Says::Says("said"),
        }
    });
    fixture.say(json!({})).await;
    let task = fixture.tasks().await.remove(0);
    fixture.is(task.id, Waiting).await;
    let question = open(&fixture, task.id).await.unwrap();
    let helped = fixture.saved(task.to_session.unwrap());
    assert!(
        helped.contains("your last question has no answer yet"),
        "{helped}"
    );

    // The helper cannot give the chat a task because it has asked it something.
    let sent = fixture.store(move |store| {
        store.task_between(task.to_session.unwrap(), question.parent_id.unwrap())
    });
    assert_eq!(sent.await, None);
    fixture.next_chat();
    fixture.sends(vec![replies(question.id, "no")], |_| Says::Says("done"));
    fixture.say(json!({})).await;
    let saved = fixture.saved(fixture.chat);
    assert!(
        saved.contains("no helper of this session has asked"),
        "{saved}"
    );
    assert!(open(&fixture, task.id).await.is_some());
}

/// After a day the helper goes on without the answer, which then comes too late.
#[tokio::test]
async fn nobody_answers_for_a_day() {
    let fixture = fixture().await;
    let (turn, task, question) = asked(&fixture, json!({})).await;
    fixture.sql(&format!(
        "UPDATE session_messages SET deadline_ms = 1 WHERE id = '{}'",
        question.id
    ));
    fixture.state.session_messages.tell_all();
    let after = fixture.is(task, Done).await;
    let closed = fixture.row(question.id).await;
    assert_eq!(
        (closed.state, closed.reason.as_deref()),
        (Failed, Some("deadline"))
    );
    let helped = fixture.saved(after.to_session.unwrap());
    assert!(helped.contains("Nobody answered your question"), "{helped}");
    let path = format!("/v1/messages/{}/answer", question.id);
    let (status, body) = post(&fixture, path, json!({ "text": "late" })).await;
    assert_eq!(
        (status, &body["error"]),
        (StatusCode::CONFLICT, &json!("question_closed"))
    );
    fixture.is(turn, Done).await;
}

/// The chat stops its own helper, whatever that does, and hears of it in the same call.
#[tokio::test]
async fn a_chat_cancels_what_it_has_sent_and_nothing_else() {
    let mut fixture = fixture().await;
    let cancel = |id: RequestId| ("session_cancel", json!({ "id": id }));
    let (turn, waits, question) = asked(&fixture, json!({})).await;
    fixture.agent("worker", "tools = ['read']\n");
    let ids = [waits, question.id, turn];
    fixture.sends(vec![send("worker", "count")], move |asked| {
        match asked.helper {
            true => Says::waits(),
            false => Says::Says("said"),
        }
    });
    fixture.say(json!({ "prompt": "begin again" })).await;
    fixture
        .asks(|asked| asked.helper && asked.begins("count"))
        .await;
    let runs = fixture.tasks().await.pop().unwrap().id;
    assert_eq!(fixture.row(runs).await.state, Running);

    let calls: Vec<_> = ids.into_iter().chain([runs]).map(cancel).collect();
    let strange = calls.clone();
    fixture.sends(calls, |_| Says::Says("done"));
    fixture.say(json!({ "prompt": "begin the end" })).await;
    let saved = fixture.saved(fixture.chat);
    assert_eq!(
        saved.matches("Not finished: somebody stopped it.").count(),
        2,
        "{saved}"
    );
    assert_eq!(
        saved.matches("this session has sent no task").count(),
        2,
        "{saved}"
    );
    for id in [waits, runs, question.id] {
        let row = fixture.row(id).await;
        assert_eq!(row.state, Cancelled);
        assert_ne!(row.reply.as_deref(), Some("owed"), "nobody is woken for it");
    }

    fixture.next_chat();
    fixture.sends(strange, |_| Says::Says("done"));
    fixture.say(json!({})).await;
    let saved = fixture.saved(fixture.chat);
    assert_eq!(
        saved.matches("this session has sent no task").count(),
        4,
        "{saved}"
    );
}

/// What the terminal and the web app show below the chat, and their way to stop one.
#[tokio::test]
async fn people_see_the_helpers_and_can_stop_each() {
    let fixture = fixture().await;
    let (turn, task, _) = asked(&fixture, json!({})).await;
    let list = get(&fixture, "/v1/running".into()).await;
    let row = fixture.row(task).await;
    assert_eq!(
        list["helpers"],
        json!([{
            "id": task, "chat": fixture.chat, "session": row.to_session,
            "title": "asker: work", "doing": "waits for an answer",
            "since_ms": row.created_ms,
        }])
    );
    let (_, answer) = post(&fixture, format!("/v1/requests/{task}/cancel"), json!({})).await;
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(fixture.row(task).await.state, Cancelled);
    let list = get(&fixture, "/v1/running".into()).await;
    assert_eq!(list["helpers"], json!([]));
    // The chat was not stopped, and hears of it.
    fixture.is(turn, Done).await;
    assert!(fixture.saved(fixture.chat).contains("somebody stopped it"));
}
