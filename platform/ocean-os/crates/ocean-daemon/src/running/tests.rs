use super::*;
use crate::{
    request_control::{register_running_request, update_request_finished},
    tests::isolated_room_fixture_state,
};
use ocean_core::{PermissionId, PromptRequest, RequestState};
use std::time::{Instant, SystemTime};
use tempfile::TempDir;

const TITLE: &str = "Paint the lighthouse stripes";

/// A saved chat whose last turn ended.
struct Chat {
    id: SessionId,
    turn: RequestId,
    client: &'static str,
    status: &'static str,
    error: Option<&'static str>,
    ended_ms: i64,
    origin: Option<&'static str>,
}

impl Chat {
    fn ended(status: &'static str) -> Self {
        Self {
            id: SessionId::new_v4(),
            turn: RequestId::new_v4(),
            client: "tui",
            status,
            error: None,
            ended_ms: Utc::now().timestamp_millis(),
            origin: None,
        }
    }

    fn save(&self, config: &TempDir) {
        let message = json!({
            "role": "user", "timestamp": 1, "content": [{ "type": "text", "text": TITLE }]
        });
        let chat = json!({
            "id": self.id, "created_ms": 1, "updated_ms": self.ended_ms, "model": "fake-ok",
            "provider": "fake", "workspace_root": "/w/coast", "cwd": "/w/coast",
            "client_type": self.client, "messages": [message],
            "last_turn_status": self.status, "last_turn_error": self.error,
            "durable_turn": {
                "request_id": self.turn, "started_ms": 1, "finished_ms": self.ended_ms,
                "prompt": TITLE, "accepted_user_boundary": 0, "origin": self.origin
            },
        });
        let folder = config.path().join("sessions/coast");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(format!("{}.json", self.id)), chat.to_string()).unwrap();
    }

    fn save_all(chats: &[Self], config: &TempDir) {
        chats.iter().for_each(|chat| chat.save(config));
    }
}

fn question(turn: RequestId) -> PermissionStatus {
    PermissionStatus {
        permission_id: PermissionId::new_v4(),
        request_id: turn,
        session_id: None,
        tool: "bash".into(),
        reason: "permission required for bash".into(),
        args: json!({ "command": "curl -H 'x-key: hunter2'" }),
        created_at: Utc::now(),
        person_required: true,
        can_always_allow: false,
        room: None,
    }
}

async fn listed(state: &AppState) -> Value {
    running(State(state.clone())).await.unwrap().0
}

async fn see(state: &AppState, id: &Value) {
    let id = id.as_str().unwrap().to_owned();
    let answer = seen(State(state.clone()), Json(Seen { id })).await.unwrap();
    assert_eq!(answer.0, json!({ "ok": true }));
}

/// The texts of the entries, in order.
fn texts(answer: &Value) -> Vec<&str> {
    let entries = answer["needs_you"].as_array().unwrap().iter();
    let mut texts: Vec<_> = entries
        .map(|entry| entry["text"].as_str().unwrap())
        .collect();
    texts.sort_unstable();
    texts
}

async fn start_turn(state: &AppState, chat: SessionId) -> RequestId {
    let mut request = PromptRequest {
        prompt: TITLE.into(),
        images: None,
        request_id: None,
        session_id: Some(chat),
        create_if_missing: true,
        max_turns: None,
        yolo: false,
        cwd: "/w/coast".into(),
        project_id: None,
        client_type: None,
        decision_token: None,
    };
    let running = RequestState::Running;
    let (turn, _) = register_running_request(&state.requests, &mut request, "", running).await;
    turn
}

#[tokio::test]
async fn a_persons_chat_that_ended_badly_is_listed_until_it_was_seen() {
    let config = tempfile::tempdir().unwrap();
    let long_ago = Utc::now().timestamp_millis() - FORGET_AFTER.as_millis() as i64 - 60_000;
    let mut chats = vec![
        Chat {
            error: Some("provider_error"),
            ..Chat::ended("failed")
        },
        Chat::ended("interrupted"),
        Chat::ended("max_turns"),
        Chat::ended("repeat"),
        // These need nobody.
        Chat::ended("completed"),
        Chat {
            error: Some("cancelled"),
            ..Chat::ended("failed")
        },
        Chat {
            client: "factory",
            ..Chat::ended("failed")
        },
        Chat {
            ended_ms: long_ago,
            ..Chat::ended("failed")
        },
    ];
    Chat::save_all(&chats, &config);
    let state = isolated_room_fixture_state(&config);

    let answer = listed(&state).await;
    assert_eq!(
        texts(&answer),
        [
            "It failed: provider_error",
            "It kept repeating the same step.",
            "It used up its model rounds.",
            "Ocean stopped while it was at work.",
        ]
    );
    assert_eq!(answer["running"], json!([]));
    let entry = |answer: &Value, chat: &Chat| {
        let mut entries = answer["needs_you"].as_array().unwrap().iter();
        entries
            .find(|entry| entry["chat"] == json!(chat.id))
            .cloned()
    };
    let failed = entry(&answer, &chats[0]).unwrap();
    assert_eq!(failed["kind"], "failed");
    assert_eq!(failed["title"], TITLE);
    assert_eq!(failed["folder"], "/w/coast");
    assert_eq!(failed["since_ms"], chats[0].ended_ms);
    assert!(failed.get("until_ms").is_none());

    see(&state, &failed["id"]).await;
    // Not on the list, so it leaves no trace.
    see(&state, &json!("failed:x")).await;
    // A restart keeps it.
    let state = isolated_room_fixture_state(&config);
    let answer = listed(&state).await;
    assert_eq!(texts(&answer).len(), 3);
    assert!(entry(&answer, &chats[0]).is_none());
    let saved = std::fs::read(config.path().join("needs-you-seen.json")).unwrap();
    let saved: Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(saved, json!({ "seen": [failed["id"]] }));

    // The same chat fails once more.
    chats[0].turn = RequestId::new_v4();
    chats[0].ended_ms += 5_000;
    chats[0].save(&config);
    let again = entry(&listed(&state).await, &chats[0]).unwrap();
    assert_ne!(again["id"], failed["id"]);
}

#[tokio::test]
async fn a_chat_that_goes_on_is_at_work_and_no_longer_failed() {
    let config = tempfile::tempdir().unwrap();
    let chat = Chat::ended("interrupted");
    chat.save(&config);
    let state = isolated_room_fixture_state(&config);
    assert_eq!(texts(&listed(&state).await).len(), 1);

    let turn = start_turn(&state, chat.id).await;
    let answer = listed(&state).await;
    assert_eq!(answer["needs_you"], json!([]));
    let mut running = answer["running"][0].clone();
    for name in ["started_ms", "last_event_ms"] {
        assert!(running[name].take().is_i64(), "{answer}");
    }
    assert_eq!(
        running,
        json!({
            "turn": turn, "chat": chat.id, "title": TITLE, "client": "tui", "kind": "chat",
            "model": "fake-ok", "folder": "/w/coast", "state": "running",
            "started_ms": null, "last_event_ms": null, "tool": null, "wake": false
        })
    );

    let done = RequestState::Completed;
    update_request_finished(&state.requests, turn, None, done, String::new(), |_| {}).await;
    assert_eq!(listed(&state).await["running"], json!([]));
}

/// The details are for the approval, which has rules of its own about who sees
/// them. A connected device gets this answer too.
#[tokio::test]
async fn a_question_names_the_tool_and_nothing_else_of_the_call() {
    let config = tempfile::tempdir().unwrap();
    let state = isolated_room_fixture_state(&config);
    let asked = PermissionStatus {
        room: Some("studio".into()),
        ..question(RequestId::new_v4())
    };
    let login = SpentLogin {
        provider: "claude-code".into(),
        account: "work".into(),
        since_ms: 1_000,
        until_ms: 61_000,
    };
    let facts = Facts {
        waiting: Vec::new(),
        requests: Vec::new(),
        permissions: vec![asked.clone()],
        tasks: Vec::new(),
        waits: Vec::new(),
        sessions: SessionOverview::default(),
        logins: vec![login],
        unsent: Vec::new(),
        now_ms: Utc::now().timestamp_millis(),
    };
    let needs_you = json!(facts.joined(&state.runtime).needs_you);
    assert_eq!(
        needs_you,
        json!([
            {
                "id": format!("question::{}:{}", asked.request_id, asked.permission_id),
                "kind": "question", "chat": null, "title": "", "folder": null,
                "since_ms": asked.created_at.timestamp_millis(),
                "text": "It asks to use `bash`.", "tool": "bash", "room": "studio"
            },
            {
                "id": "plan_empty:claude-code:work:1000", "kind": "plan_empty", "chat": null,
                "title": "claude-code", "folder": null, "since_ms": 1_000,
                "text": "The plan of the login `work` is used up.", "until_ms": 61_000
            }
        ])
    );
}

#[tokio::test]
async fn the_observatory_gets_ids_and_codes() {
    let config = tempfile::tempdir().unwrap();
    let chat = Chat {
        error: Some("provider_error"),
        ..Chat::ended("failed")
    };
    chat.save(&config);
    let state = isolated_room_fixture_state(&config);
    let since = DateTime::from_timestamp_millis(chat.ended_ms).unwrap();
    assert_eq!(
        json!(attention(&state).await),
        json!([{
            "execution_id": chat.turn, "priority": "critical", "reason": "execution_error",
            "occurred_at": since.to_rfc3339(), "dismissed": false, "interrupted": false
        }])
    );
    let answer = listed(&state).await;
    see(&state, &answer["needs_you"][0]["id"]).await;
    assert!(attention(&state).await.is_empty());
}

#[tokio::test]
async fn a_long_list_of_chats_is_answered_without_opening_one() {
    let config = tempfile::tempdir().unwrap();
    let chats: Vec<_> = (0..3_000).map(|_| Chat::ended("completed")).collect();
    Chat::save_all(&chats, &config);
    // A change made just now could still be followed by one with the same time.
    let folder = config.path().join("sessions/coast");
    let hour_ago = SystemTime::now() - Duration::from_secs(3_600);
    let settle = |path: &Path| {
        let file = std::fs::File::open(path).unwrap();
        file.set_modified(hour_ago).unwrap();
    };
    for file in std::fs::read_dir(&folder).unwrap() {
        settle(&file.unwrap().path());
    }
    settle(&folder);
    let state = isolated_room_fixture_state(&config);
    listed(&state).await;
    start_turn(&state, chats[7].id).await;

    let reads = state.runtime.session_file_reads();
    let asked = Instant::now();
    let answer = listed(&state).await;
    let took = asked.elapsed();
    assert_eq!(answer["running"][0]["title"], TITLE);
    assert_eq!(state.runtime.session_file_reads(), reads);
    // 50 ms is the aim; a busy test machine gets more.
    assert!(took < Duration::from_millis(500), "{took:?}");
}

#[test]
fn a_silent_turn_says_what_it_waits_for() {
    let says = |tool: Option<&str>, waits_for_disk| {
        let turn = Turn {
            chat: None,
            id: RequestId::new_v4(),
            title: String::new(),
            folder: None,
        };
        let signs = TurnSigns {
            last_heard_ms: 1,
            tool: tool.map(str::to_owned),
            question: None,
            waits_for_disk,
            silent: true,
        };
        silence(turn, &signs, false).unwrap().text
    };
    assert!(says(None, false).starts_with("Nothing came from it"));
    assert!(says(Some("bash"), false).starts_with("`bash` is still at work"));
    assert!(says(None, true).starts_with("The disk with its folder does not answer."));
}

/// Nobody wrote it, so whoever finds it here has to know where it comes from.
#[tokio::test]
async fn a_turn_that_ocean_started_says_so() {
    let config = tempfile::tempdir().unwrap();
    let chat = Chat {
        origin: Some(ocean_core::TURN_ORIGIN_WAKE),
        ..Chat::ended("failed")
    };
    chat.save(&config);
    let state = isolated_room_fixture_state(&config);
    let answer = listed(&state).await;
    assert_eq!(texts(&answer), ["Ocean woke this chat. It failed."]);

    let turn = start_turn(&state, chat.id).await;
    let mut requests = state.requests.write().await;
    requests.get_mut(&turn).unwrap().status.wake = true;
    drop(requests);
    assert_eq!(listed(&state).await["running"][0]["wake"], true);
    let facts = Facts {
        requests: requests_snapshot(&state.requests).await,
        permissions: vec![question(turn), question(RequestId::new_v4())],
        tasks: Vec::new(),
        waits: Vec::new(),
        sessions: SessionOverview::default(),
        logins: Vec::new(),
        waiting: Vec::new(),
        unsent: Vec::new(),
        now_ms: 0,
    };
    let answer = json!({ "needs_you": facts.joined(&state.runtime).needs_you });
    let own = "It asks to use `bash`.";
    assert_eq!(
        texts(&answer),
        [own, "Ocean woke this chat. It asks to use `bash`."]
    );
}

/// Both are said in one entry. A helper of the chat is at work meanwhile, and nobody has
/// to care for it, however long it is silent.
#[tokio::test]
async fn a_woken_chat_that_waits_is_one_entry_and_a_helper_needs_nobody() {
    let config = tempfile::tempdir().unwrap();
    let chat = Chat::ended("failed");
    chat.save(&config);
    let state = isolated_room_fixture_state(&config);
    let message = RequestId::new_v4();
    let route = json!({ "provider": "glm", "model": "glm-5.4", "until": 60 });
    let body = json!({
        "config_dir": "", "request": { "prompt": "", "cwd": "/w" },
        "wait": {
            "routes": [route], "since_ms": 1, "began_ms": 1, "at_least_ms": 0, "refusals": 0,
            "restarted": false,
        },
    });
    let row = SessionMessage {
        state: SessionMessageState::Waiting,
        not_before_ms: Some(60_000),
        body: Some(body.to_string()),
        turn_id: chat.turn,
        woken: true,
        ..SessionMessage::new(message, Some(chat.id), 1)
    };
    let messages = &state.session_messages;
    messages
        .with_store(move |store| store.wait_for_provider(&row))
        .await
        .unwrap();
    let answer = listed(&state).await;
    assert_eq!(answer["needs_you"], json!([]), "it did not fail");
    let [entry] = &answer["running"].as_array().unwrap()[..] else {
        panic!("{answer}")
    };
    assert_eq!(entry["chat"], json!(chat.id));
    assert_eq!(
        (&entry["wake"], &entry["state"]),
        (&json!(true), &json!("waiting"))
    );
    assert_eq!(entry["waiting"]["message"], json!(message));

    let silent = TurnSigns {
        last_heard_ms: 1,
        tool: None,
        question: None,
        waits_for_disk: false,
        silent: true,
    };
    let of_nobody = || Turn {
        chat: None,
        id: chat.turn,
        title: String::new(),
        folder: None,
    };
    assert!(silence(of_nobody(), &silent, false).is_some());
    assert!(silence(of_nobody(), &silent, true).is_none());
}

/// Without a session that is known yet, the task itself has a name.
#[test]
fn a_helper_says_what_it_does_now() {
    let settings = json!({
        "config_dir": "", "request": { "prompt": "", "cwd": "/w", "title": "reader: count" },
    });
    let doing = |state, reason: Option<&str>, tool: Option<&str>| {
        let task = SessionMessage {
            state,
            reason: reason.map(str::to_owned),
            settings: Some(settings.to_string()),
            ..SessionMessage::new(RequestId::new_v4(), None, 1)
        };
        let helper = helper(&task, None, tool.map(str::to_owned));
        assert_eq!(helper.title, "reader: count");
        helper.doing
    };
    use SessionMessageState::{Queued, Running, Waiting};
    assert_eq!(doing(Queued, None, None), "waits to start");
    assert_eq!(doing(Running, None, None), "thinks");
    assert_eq!(doing(Running, None, Some("grep")), "uses grep");
    let failed = Some("provider_error");
    assert_eq!(doing(Waiting, failed, None), "waits for its helpers");
    assert_eq!(
        doing(Waiting, Some("question"), None),
        "waits for an answer"
    );
}

/// A message that no session sent has nobody to be told, so a person hears of it here,
/// once, until it was seen. One that a session sent is told there instead.
#[tokio::test]
async fn a_failed_message_that_no_session_sent_needs_a_person_and_a_sent_one_does_not() {
    let config = tempfile::tempdir().unwrap();
    let state = isolated_room_fixture_state(&config);
    fn shown(answer: &Value, id: RequestId) -> Vec<&Value> {
        answer["needs_you"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry.get("message") == Some(&json!(id)))
            .collect()
    }
    let row = |id: u128, sender: Option<SessionId>, reason: &str, at: i64| SessionMessage {
        from_label: "grokbot".into(),
        reason: Some(reason.to_owned()),
        from_session: sender,
        started_ms: Some(at - 10),
        ..SessionMessage::new(RequestId::from_u128(id), None, at - 20)
    };
    let now = Utc::now().timestamp_millis();
    let late = now - 1_000;
    let long_ago = now - FORGET_AFTER.as_millis() as i64 - 60_000;
    let sender = Some(SessionId::from_u128(9));
    let rows = [
        (
            row(1, None, SessionMessage::DEADLINE, late),
            SessionMessageState::Failed,
            late,
        ),
        (
            row(2, sender, SessionMessage::DEADLINE, late),
            SessionMessageState::Failed,
            late,
        ),
        (
            row(3, None, SessionMessage::CANCELLED, late),
            SessionMessageState::Cancelled,
            late,
        ),
        (
            row(4, None, SessionMessage::DEADLINE, long_ago),
            SessionMessageState::Failed,
            long_ago,
        ),
    ];
    let ids = [rows[0].0.id, rows[1].0.id, rows[2].0.id, rows[3].0.id];
    state
        .session_messages
        .with_store(move |store| {
            for (row, state, at) in rows {
                store.insert(&row)?;
                store.finish(row.id, state, row.reason.as_deref(), Some("{}"), at)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let answer = listed(&state).await;
    let [entry] = &shown(&answer, ids[0])[..] else {
        panic!("{answer}")
    };
    assert_eq!(entry["kind"], "failed");
    assert_eq!(entry["chat"], json!(null));
    assert_eq!(entry["title"], "grokbot");
    assert_eq!(entry["since_ms"], late);
    assert_eq!(
        entry["text"],
        "A message that no session sent failed: its time ran out."
    );
    assert!(
        ids[1..].iter().all(|id| shown(&answer, *id).is_empty()),
        "a sent, a cancelled and a forgotten one need nobody here"
    );

    see(&state, &entry["id"]).await;
    let answer = listed(&state).await;
    assert!(shown(&answer, ids[0]).is_empty(), "it was seen");
    let ended = |at: i64| SessionMessage {
        finished_ms: Some(at),
        ..row(1, None, SessionMessage::DEADLINE, at)
    };
    assert_ne!(
        unsent_failure(ended(late)).id,
        unsent_failure(ended(now - 2_000)).id
    );
    assert_eq!(unsent_failure(ended(late)).turn, Some(ids[0]));
}
