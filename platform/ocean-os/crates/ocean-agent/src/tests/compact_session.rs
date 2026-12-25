//! `/compact` hides older messages behind a summary. It never removes a saved
//! row, and it leaves the session alone when the summary cannot be trusted.

use super::session_goal::{bytes, Requests};
use super::*;
use ocean_protocol::AssistantMessageEvent;

const WINDOW: u32 = 24_000;

/// Turns go to `requests`; `/compact` gets one reply made of `content`.
fn chat(dir: &Path, requests: &Arc<Requests>, reason: StopReason, text: &str) -> AgentRuntime {
    let mut rt = runtime(
        dir.to_path_buf(),
        provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
    );
    rt.state.write().unwrap().model.context_window = WINDOW;
    rt.test_turn_provider = Some(TestCompactProvider(requests.clone()));
    summarizer(&mut rt, reason, vec![Content::text(text)]);
    rt
}

fn summarizer(
    rt: &mut AgentRuntime,
    reason: StopReason,
    content: Vec<Content>,
) -> Arc<std::sync::atomic::AtomicUsize> {
    let mut message = scripted_assistant("");
    message.content = content;
    message.stop_reason = reason;
    script(rt, vec![AssistantMessageEvent::Done { reason, message }])
}

fn script(
    rt: &mut AgentRuntime,
    script: Vec<AssistantMessageEvent>,
) -> Arc<std::sync::atomic::AtomicUsize> {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    rt.test_compact_provider = Some(TestCompactProvider(Arc::new(ScriptedCompactProvider {
        calls: calls.clone(),
        script,
    })));
    calls
}

fn stored(rt: &AgentRuntime, id: SessionId) -> session::Session {
    session::load(&rt.config_dir, id).unwrap()
}

/// What the model reads of the saved session.
fn sent(session: &session::Session) -> Vec<Message> {
    let history = session.context_history.as_ref().expect("compacted");
    history.project(&session.messages)
}

fn texts(message: &Message) -> Vec<&str> {
    let Message::User { content, .. } = message else {
        panic!("expected a user message: {message:?}");
    };
    content.iter().filter_map(Content::as_text).collect()
}

/// 260 rows of an invented chat. The latest request, with a picture, is older
/// than the messages that a compaction keeps.
fn long_chat() -> (Vec<Message>, Message) {
    let request = build_user_message(
        "[TUI] Port the \"parser\".\n\n  Keep the tests.  ".into(),
        Some(&[PromptImage {
            data: "AAECAw==".into(),
            mime_type: "image/png".into(),
        }]),
    );
    let mut rows: Vec<_> = (0..219)
        .map(|i| Message::user_text(format!("older message {i}")))
        .collect();
    rows.push(request.clone());
    rows.extend((0..20).flat_map(|i| tool_round(&format!("read-{i}"), 1)));
    (rows, request)
}

#[tokio::test]
async fn compact_session_hides_older_rows_behind_a_summary_and_keeps_them_all() {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(Requests::default());
    let mut rt = chat(dir.path(), &requests, StopReason::Stop, " The goal. \n");
    let (original, request) = long_chat();
    let (id, _) = seeded_session(&rt, original.clone());
    let mut marked = stored(&rt, id);
    AgentRuntime::mark_turn_started(
        &mut marked,
        RequestId::new_v4(),
        "Port the parser.",
        None,
        None,
        false,
        None,
        None,
        None,
    );
    marked.durable_turn.as_mut().unwrap().accepted_user_boundary = Some(220);
    session::save(&rt.config_dir, &marked).unwrap();

    let split = compact_protected_split(&original, WINDOW);
    assert!(split > 220, "the latest request is hidden too");
    let res = rt.compact_session(id).await.unwrap();
    assert!(res.ok, "{}", res.stderr);
    assert_eq!(res.elided_messages, split as u64);

    let saved = stored(&rt, id);
    assert_eq!(bytes(&saved.messages), bytes(&original));
    let turn = saved.durable_turn.as_ref().unwrap();
    assert_eq!(turn.accepted_user_boundary, Some(220));
    let view = sent(&saved);
    assert_eq!(bytes(&view[1..]), bytes(&original[split..]));
    let Message::User { content, .. } = &view[0] else {
        panic!("the summary is sent as a user message");
    };
    let Message::User { content: asked, .. } = &request else {
        unreachable!()
    };
    let model = rt.snapshot().model.id;
    assert_eq!(
        content[0],
        Content::text(format!(
            "[Ocean summary of {split} earlier messages, written by {model}. The user did not \
             write this.]\n\nLatest request, word for word:\n"
        ))
    );
    assert_eq!(content[1..3], asked[..]);
    assert_eq!(content[3..], [Content::text("\n\nSummary:\nThe goal.")]);

    // Nothing new to summarize: no model call, and the summary stays.
    let calls = summarizer(&mut rt, StopReason::Stop, vec![Content::text("again")]);
    let again = rt.compact_session(id).await.unwrap();
    assert!(again.ok && again.elided_messages == 0);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(bytes(&sent(&stored(&rt, id))), bytes(&view));

    // The next turn sends the summary, the kept rows and the new message.
    session_goal::turn(&rt, id, "and then?", "tui").await;
    let requests = requests.0.lock().unwrap();
    let messages = &requests[0].messages;
    assert_eq!(messages.len(), view.len() + 1);
    assert_eq!(bytes(&messages[..view.len()]), bytes(&view));
    let latest = session_goal::latest_user_text(&requests[0]);
    assert_eq!(latest, "[TUI] and then?");
}

#[tokio::test]
async fn compact_session_refuses_a_summary_that_cannot_stand_for_the_chat() {
    let call = Content::ToolCall {
        id: "call".into(),
        name: "read".into(),
        arguments: serde_json::json!({}),
        thought_signature: None,
    };
    let done = |reason, content| {
        let mut message = scripted_assistant("");
        message.content = content;
        vec![AssistantMessageEvent::Done { reason, message }]
    };
    let text = || Content::text("A good summary.");
    let cut_off = "the summary was cut off; the conversation is unchanged";
    let none = "the model wrote no summary; the conversation is unchanged";
    let (original, _) = long_chat();
    let hidden = &original[..compact_protected_split(&original, WINDOW)];
    let half: usize = hidden.iter().map(estimate_message_tokens).sum::<usize>() / 2;
    let long = "s".repeat(half * 4 + 8);
    for (events, reason) in [
        (done(StopReason::Length, vec![text()]), cut_off),
        (done(StopReason::Length, vec![]), cut_off),
        (
            vec![AssistantMessageEvent::TextDelta {
                content_index: 0,
                delta: "A good".into(),
            }],
            cut_off,
        ),
        (done(StopReason::ToolUse, vec![text(), call.clone()]), none),
        (done(StopReason::Stop, vec![text(), call]), none),
        (done(StopReason::Stop, vec![Content::text(" \n")]), none),
        (
            done(StopReason::Stop, vec![Content::text(long)]),
            "the summary is not much shorter than what it replaces; the conversation is unchanged",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut rt = chat(dir.path(), &Arc::default(), StopReason::Stop, "");
        let calls = script(&mut rt, events);
        let (id, path) = seeded_session(&rt, original.clone());
        let before = std::fs::read(&path).unwrap();
        let res = rt.compact_session(id).await.unwrap();
        assert!(!res.ok && res.sync.is_none());
        assert_eq!((res.stderr.as_str(), res.elided_messages), (reason, 0));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(std::fs::read(&path).unwrap(), before, "{reason}");
    }
}

#[tokio::test]
async fn compact_session_leaves_room_for_the_whole_summary() {
    for (window, output, asked) in [
        (128_000, 8_192, 8_192),
        (400_000, 128_000, 16_000),
        (32_000, 16_000, 8_000),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut rt = chat(dir.path(), &Arc::default(), StopReason::Stop, "");
        {
            let model = &mut rt.state.write().unwrap().model;
            model.context_window = window;
            model.max_tokens = output;
        }
        let provider = Arc::new(CapturingCompactProvider::default());
        rt.test_compact_provider = Some(TestCompactProvider(provider.clone()));
        let (id, _) = seeded_session(&rt, long_chat().0);
        let res = rt.compact_session(id).await.unwrap();
        assert!(res.ok, "{}", res.stderr);
        let request = provider.request.lock().unwrap();
        assert_eq!(request.as_ref().unwrap().2.max_tokens, Some(asked));
    }
}

/// Every way to write a compacted session keeps the rows it read: turns of each
/// kind of client, a failed turn, the fake model, another compaction, and a
/// restart in the middle of a turn.
#[tokio::test]
async fn compact_session_starts_a_history_that_only_grows() {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(Requests::default());
    let open = |text: &str| chat(dir.path(), &requests, StopReason::Stop, text);
    let rt = open("First summary.");
    let (id, _) = seeded_session(&rt, long_chat().0);
    let mut before = stored(&rt, id).messages;
    let mut grown = |rt: &AgentRuntime, by: usize, what: &str| {
        let saved = stored(rt, id).messages;
        assert_eq!(saved.len(), before.len() + by, "{what}");
        assert_eq!(bytes(&saved[..before.len()]), bytes(&before), "{what}");
        before = saved;
    };

    assert!(rt.compact_session(id).await.unwrap().ok);
    grown(&rt, 0, "a compaction");
    for client in ["tui", "room", "acp-zed", "web"] {
        session_goal::turn(&rt, id, "go on", client).await;
        grown(&rt, 2, client);
    }

    let mut failing = open("");
    failing.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
        calls: Default::default(),
        rounds: vec![vec![AssistantMessageEvent::Error {
            reason: StopReason::Error,
            error: scripted_assistant(""),
        }]],
    })));
    let mut req = prompt_req("this one fails", Some(id));
    req.client_type = Some("web".into());
    assert!(!failing.prompt(req, PromptControl::yolo(true)).await.ok);
    grown(&failing, 1, "a failed turn");

    let fake = runtime(
        dir.path().to_path_buf(),
        provider_config(ProviderId::Fake, "fake-ok", false),
    );
    session_goal::turn(&fake, id, "the fake model", "web").await;
    grown(&fake, 2, "the fake model");

    let rt = open("Second summary.");
    for i in 0..12 {
        session_goal::turn(&rt, id, &format!("step {i}"), "room").await;
        grown(&rt, 2, "a turn");
    }
    assert!(rt.compact_session(id).await.unwrap().elided_messages > 0);
    grown(&rt, 0, "another compaction");
    let first = sent(&stored(&rt, id));
    let summary = texts(&first[0]).concat();
    assert!(summary.contains("Second summary.") && !summary.contains("First summary."));

    let mut running = stored(&rt, id);
    let request_id = RequestId::new_v4();
    AgentRuntime::mark_turn_started(
        &mut running,
        request_id,
        "cut short",
        None,
        None,
        false,
        None,
        None,
        None,
    );
    session::save(&rt.config_dir, &running).unwrap();
    let rt = open("");
    assert!(rt.interrupt_unfinished_turns().is_empty());
    grown(&rt, 0, "a restart");
    session_goal::turn(&rt, id, "after the restart", "tui").await;
    grown(&rt, 2, "a turn after a restart");
}

/// Hidden rows are not sent, so they must not make the next turn blank newer
/// tool output as if the window were filling up.
#[tokio::test]
async fn compact_session_does_not_cost_the_next_turn_its_tool_output() {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(Requests::default());
    let rt = chat(dir.path(), &requests, StopReason::Stop, "The goal.");
    let mut rows: Vec<_> = (0..40).map(|_| big_user(1_200)).collect();
    rows.push(Message::user_text("Read the file."));
    let read = tool_round("kept", 8);
    rows.extend(read.clone());
    rows.push(Message::Assistant(scripted_assistant("Read it.")));
    let (id, _) = seeded_session(&rt, rows);
    assert!(rt.compact_session(id).await.unwrap().ok);

    session_goal::turn(&rt, id, &"y".repeat(12_000), "web").await;
    let requests = requests.0.lock().unwrap();
    let result = requests[0]
        .messages
        .iter()
        .find(|message| matches!(message, Message::ToolResult(_)));
    assert_eq!(
        serde_json::to_value(result).unwrap(),
        serde_json::to_value(&read[1]).unwrap()
    );
}

/// All that a compaction could hide is a request that it has to repeat.
#[tokio::test]
async fn compact_session_does_not_summarize_a_request_that_it_keeps_anyway() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = chat(dir.path(), &Arc::default(), StopReason::Stop, "");
    let calls = summarizer(&mut rt, StopReason::Stop, vec![Content::text("The goal.")]);
    let mut rows = vec![big_user(8_000)];
    rows.extend((0..10).flat_map(|i| tool_round(&format!("read-{i}"), 1)));
    assert_eq!(compact_protected_split(&rows, WINDOW), 1);
    let (id, path) = seeded_session(&rt, rows);
    let before = std::fs::read(&path).unwrap();
    let res = rt.compact_session(id).await.unwrap();
    assert!(res.ok && res.elided_messages == 0, "{}", res.stderr);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

/// Before summaries repeated the request, they were stored as an answer of the
/// assistant. The next compaction finds the request in the saved rows.
#[tokio::test]
async fn compact_session_reads_the_request_behind_an_older_summary() {
    let dir = tempfile::tempdir().unwrap();
    let rt = chat(dir.path(), &Arc::default(), StopReason::Stop, "The goal.");
    let (mut rows, request) = long_chat();
    rows.extend((20..30).flat_map(|i| tool_round(&format!("read-{i}"), 1)));
    let (id, path) = seeded_session(&rt, rows.clone());
    let mut file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    file["context_history"] = serde_json::json!({"compaction": {
        "elided": 240,
        "summary": Message::Assistant(scripted_assistant("An older summary.")),
    }});
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();

    let res = rt.compact_session(id).await.unwrap();
    assert!(res.ok && res.elided_messages > 0, "{}", res.stderr);
    let saved = stored(&rt, id);
    assert_eq!(bytes(&saved.messages), bytes(&rows));
    let summary = &sent(&saved)[0];
    assert_eq!(texts(summary)[1], texts(&request)[0]);
}
