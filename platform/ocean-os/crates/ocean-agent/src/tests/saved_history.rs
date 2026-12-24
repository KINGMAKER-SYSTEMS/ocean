//! A saved chat only grows. What a model is sent is a shaped copy, and older
//! messages leave it only in rare recorded steps.

use super::session_goal::{bytes, turn, Requests};
use super::*;
use ocean_core::{CONTINUATION_IN_FULL, CONTINUATION_MARKER};
use ocean_protocol::AssistantMessageEvent;
use ocean_runtime::context_checkpoint::COMPACTED_NOTICE;

/// A runtime whose model is served by `requests` and has `window`.
fn chat(dir: &Path, requests: &Arc<Requests>, window: u32) -> AgentRuntime {
    let route = provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false);
    chat_on(route, dir, requests, window)
}

fn chat_on(
    route: ProviderConfig,
    dir: &Path,
    requests: &Arc<Requests>,
    window: u32,
) -> AgentRuntime {
    let mut rt = runtime(dir.to_path_buf(), route);
    {
        let model = &mut rt.state.write().unwrap().model;
        model.context_window = window;
        model.max_tokens = window / 4;
    }
    rt.test_turn_provider = Some(TestCompactProvider(requests.clone()));
    rt
}

fn stored(rt: &AgentRuntime, id: SessionId) -> session::Session {
    session::load(&rt.config_dir, id).unwrap()
}

/// Two rows for each round: tool output of `kb` KB each, with reasoning.
fn rounds(count: usize, kb: usize) -> Vec<Message> {
    let mut rows: Vec<_> = (0..count)
        .flat_map(|i| tool_round(&format!("read-{i}"), kb))
        .collect();
    for row in &mut rows {
        if let Message::Assistant(answer) = row {
            answer.content.insert(
                0,
                Content::Thinking {
                    thinking: "private".into(),
                    thinking_signature: None,
                },
            );
        }
    }
    rows
}

/// A turn of any kind of client, on any route, keeps the rows that it read,
/// whatever it sends of them. That includes a room chat and a helper chat.
#[tokio::test]
async fn every_turn_only_adds_rows() {
    for (provider, model) in [
        (ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL),
        (ProviderId::Anthropic, "claude-haiku-5-5"),
        (ProviderId::MiniMax, "MiniMax-M2"),
        (ProviderId::Glm, "glm-5.4"),
    ] {
        // Trimmed, sent whole, and hidden.
        for window in [16_384, 1_000_000, 64_000] {
            let dir = tempfile::tempdir().unwrap();
            let requests = Arc::new(Requests::default());
            let open = || {
                let route = provider_config(provider.clone(), model, true);
                chat_on(route, dir.path(), &requests, window)
            };
            let mut rows = vec![Message::user_text("the first request")];
            rows.extend(rounds(124, 1));
            rows.push(Message::Assistant(scripted_assistant("Read them.")));
            assert_eq!(rows.len(), 250);
            let (id, _) = seeded_session(&open(), rows.clone());
            for client in ["tui", "surface-web", "room", "ocean-subagent", "factory"] {
                let rt = open();
                turn(&rt, id, "go on", client).await;
                let saved = stored(&rt, id);
                let case = format!("{model}, {window}, {client}");
                assert_eq!(saved.messages.len(), rows.len() + 2, "{case}");
                assert_eq!(bytes(&saved.messages[..rows.len()]), bytes(&rows), "{case}");
                // Versions that cut other sessions keep one with this field whole.
                assert!(saved.context_history.is_some(), "{case}");
                rows = saved.messages;
            }
            let sent = bytes(&requests.0.lock().unwrap()[0].messages);
            let hidden = sent.contains("Ocean hid the oldest");
            assert_eq!(hidden, window == 64_000, "{model}, {window}");
            let whole = sent.matches(&"x".repeat(1024)).count();
            assert_eq!(whole == 124, window == 1_000_000, "{model}: {whole}");
        }
    }
}

/// A small window is still served by blanking old tool output, in the request
/// alone.
#[tokio::test]
async fn a_small_window_gets_old_tool_output_blanked_and_the_chat_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(Requests::default());
    let route = provider_config(ProviderId::Ollama, "fixture", false);
    let rt = chat_on(route, dir.path(), &requests, 16_384);
    let mut rows = vec![Message::user_text("start")];
    rows.extend(rounds(10, 4));
    let (id, _) = seeded_session(&rt, rows.clone());
    turn(&rt, id, "go on", "surface-web").await;
    let sent = bytes(&requests.0.lock().unwrap()[0].messages);
    assert!(sent.matches(COMPACTION_MARKER).count() >= 5, "{sent}");
    assert!(sent.contains(&"x".repeat(4_096)), "the newest stays");
    let saved = stored(&rt, id);
    assert_eq!(bytes(&saved.messages[..rows.len()]), bytes(&rows));
}

/// Neither the number of rows nor half a window of tool output changes what was
/// already sent: each request starts with the one before it.
#[tokio::test]
async fn requests_under_the_budget_share_their_whole_start() {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(Requests::default());
    let rt = chat(dir.path(), &requests, 200_000);
    rt.state.write().unwrap().model.max_tokens = 8_000;
    let mut rows = vec![Message::user_text("start")];
    rows.extend(rounds(100, 4));
    assert!(outgrows_half(&rows, 200_000));
    let (id, _) = seeded_session(&rt, rows);
    for prompt in ["one", "two", "three"] {
        turn(&rt, id, prompt, "surface-web").await;
    }
    let requests = requests.0.lock().unwrap();
    assert_eq!(requests[0].messages.len(), 202);
    for pair in requests.windows(2) {
        let start = &pair[1].messages[..pair[0].messages.len()];
        assert_eq!(bytes(start), bytes(&pair[0].messages));
    }
}

#[tokio::test]
async fn a_chat_over_its_budget_records_one_step_and_keeps_every_row() {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(Requests::default());
    let rt = chat(dir.path(), &requests, 200_000);
    let mut rows = vec![Message::user_text("Port the parser.")];
    rows.extend(rounds(150, 4));
    let (id, _) = seeded_session(&rt, rows.clone());
    let step = || {
        let saved = serde_json::to_value(stored(&rt, id)).unwrap();
        saved["context_history"]["compaction"].clone()
    };

    // The turn that takes the step fails, so the provider measured nothing.
    let mut failing = chat(dir.path(), &requests, 200_000);
    failing.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
        calls: Default::default(),
        rounds: vec![vec![AssistantMessageEvent::Error {
            reason: StopReason::Error,
            error: scripted_assistant(""),
        }]],
    })));
    let mut req = prompt_req("this one fails", Some(id));
    req.client_type = Some("surface-web".into());
    assert!(!failing.prompt(req, PromptControl::yolo(true)).await.ok);
    let taken = step();
    assert!(taken["elided"].as_u64().unwrap() > 150, "{taken}");

    for prompt in ["one", "two", "three"] {
        turn(&rt, id, prompt, "surface-web").await;
        assert_eq!(step(), taken, "{prompt}");
    }
    let saved = stored(&rt, id).messages;
    assert_eq!(saved.len(), rows.len() + 1 + 3 * 2);
    assert_eq!(bytes(&saved[..rows.len()]), bytes(&rows));

    let requests = requests.0.lock().unwrap();
    let Message::User { content, .. } = &requests[0].messages[0] else {
        panic!("a user message stands for the hidden rows");
    };
    assert_eq!(
        content[0].as_text().unwrap(),
        format!(
            "Ocean hid the oldest {} messages to stay within this model's limit. They are still \
             saved.\n\nLatest request, word for word:\n",
            taken["elided"]
        )
    );
    assert_eq!(content[1..], [Content::text("Port the parser.")]);
    for pair in requests.windows(2) {
        let start = &pair[1].messages[..pair[0].messages.len()];
        assert_eq!(bytes(start), bytes(&pair[0].messages));
    }
}

/// The text of the message that stands for the hidden rows, part by part.
fn first_sent(rt: &AgentRuntime, id: SessionId) -> Vec<String> {
    let saved = stored(rt, id);
    let history = saved.context_history.unwrap();
    let Message::User { content, .. } = &history.project(&saved.messages)[0] else {
        panic!("a user message stands for the hidden rows");
    };
    let parts = content.iter().filter_map(Content::as_text);
    parts.map(str::to_owned).collect()
}

fn summarizer(text: &str) -> Option<TestCompactProvider> {
    Some(TestCompactProvider(Arc::new(ScriptedCompactProvider {
        calls: Default::default(),
        script: vec![AssistantMessageEvent::Done {
            reason: StopReason::Stop,
            message: scripted_assistant(text),
        }],
    })))
}

/// The request trim and `/compact` count a picture as the budget does, not by its
/// base64: a chat of screenshots far under its budget is sent whole.
#[tokio::test]
async fn screenshots_push_no_message_out() {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(Requests::default());
    let route = provider_config(ProviderId::Anthropic, "claude-sonnet-4-6", true);
    let mut rt = chat_on(route, dir.path(), &requests, 1_000_000);
    let mut rows = vec![Message::user_text("Make the page look right.")];
    rows.extend(rounds(30, 0));
    for row in &mut rows {
        if let Message::ToolResult(result) = row {
            result.content.push(Content::Image {
                data: "A".repeat(250_000),
                mime_type: "image/jpeg".into(),
            });
        }
    }
    let (id, _) = seeded_session(&rt, rows.clone());
    for prompt in ["one", "two"] {
        turn(&rt, id, prompt, "surface-web").await;
    }
    {
        let requests = requests.0.lock().unwrap();
        assert_eq!(requests[0].messages.len(), rows.len() + 1);
        let start = &requests[1].messages[..rows.len() + 1];
        assert_eq!(bytes(start), bytes(&requests[0].messages));
    }
    let history = serde_json::to_value(stored(&rt, id).context_history).unwrap();
    assert_eq!(history, serde_json::json!({}));

    rt.test_compact_provider = summarizer("The goal.");
    let res = rt.compact_session(id).await.unwrap();
    assert!(res.ok && res.elided_messages > 0, "{}", res.stderr);
}

/// After a restart the daemon asks for the rest of a turn. That is not the user's
/// request, unless it holds the only copy of it.
#[tokio::test]
async fn a_continuation_does_not_pass_for_the_latest_request() {
    let continued = |quoted: &str| format!("[TUI] {CONTINUATION_MARKER}\n{quoted}\nPort");
    let excerpt = continued("The request below is an excerpt.");
    let in_full = continued(CONTINUATION_IN_FULL);
    let request = "[TUI] Port the parser.\nKeep the tests.";
    for (continuation, latest) in [(&excerpt, request), (&in_full, in_full.as_str())] {
        for compact in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut rt = chat(dir.path(), &Arc::default(), 200_000);
            let mut rows = vec![
                Message::user_text(request),
                Message::user_text(continuation.as_str()),
            ];
            rows.extend(rounds(150, 4));
            let (id, _) = seeded_session(&rt, rows);
            if compact {
                rt.test_compact_provider = summarizer("The goal.");
                let res = rt.compact_session(id).await.unwrap();
                assert!(res.ok, "{}", res.stderr);
            } else {
                turn(&rt, id, "go on", "tui").await;
            }
            assert_eq!(first_sent(&rt, id)[1], latest, "compact: {compact}");
        }
    }
}

/// An earlier version deleted what its summary stands for, so a step that hides
/// that summary repeats it.
#[tokio::test]
async fn a_step_keeps_the_summary_of_an_earlier_version() {
    let dir = tempfile::tempdir().unwrap();
    let rt = chat(dir.path(), &Arc::default(), 200_000);
    let mut rows = vec![
        Message::user_text(COMPACTED_NOTICE),
        Message::Assistant(scripted_assistant("They port the parser.")),
    ];
    rows.extend(rounds(150, 4));
    let (id, _) = seeded_session(&rt, rows);
    turn(&rt, id, "go on", "tui").await;
    let first = first_sent(&rt, id);
    assert!(first[0].ends_with("A model wrote the summary below."));
    assert_eq!(first[1..], ["\n\nSummary:\nThey port the parser."]);
}

/// A restart in the middle of a turn of a long chat: the row of the request, the
/// work saved after it and the marker all agree.
#[tokio::test]
async fn an_interrupted_turn_of_a_long_chat_is_found_at_its_request() {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(Requests::default());
    let mut rt = chat(dir.path(), &requests, 200_000);
    let mut rows = vec![Message::user_text("start")];
    rows.extend(rounds(149, 1));
    rows.push(Message::Assistant(scripted_assistant("Read them.")));
    assert_eq!(rows.len(), 300);
    let (id, _) = seeded_session(&rt, rows.clone());
    let mut call = scripted_assistant("");
    call.content = vec![Content::ToolCall {
        id: "list".into(),
        name: "ls".into(),
        arguments: serde_json::json!({"path": "."}),
        thought_signature: None,
    }];
    call.stop_reason = StopReason::ToolUse;
    rt.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
        calls: Default::default(),
        rounds: vec![
            vec![AssistantMessageEvent::Done {
                reason: StopReason::ToolUse,
                message: call,
            }],
            vec![AssistantMessageEvent::Error {
                reason: StopReason::Error,
                error: scripted_assistant(""),
            }],
        ],
    })));
    let mut req = prompt_req("the interrupted request", Some(id));
    req.request_id = Some(RequestId::new_v4());
    req.cwd = dir.path().display().to_string();
    req.client_type = Some("surface-web".into());
    // The daemon stops before it can record how the turn ended.
    let ended = rt
        .run_prompt(req, PromptControl::yolo(true), &rt.snapshot(), false)
        .await;
    assert!(ended.is_err());
    let rt = chat(dir.path(), &requests, 200_000);
    assert!(rt.interrupt_unfinished_turns().is_empty());
    let saved = stored(&rt, id);
    assert_eq!(saved.last_turn_status.as_deref(), Some("interrupted"));
    assert_eq!(saved.messages.len(), 303);
    assert_eq!(bytes(&saved.messages[..300]), bytes(&rows));
    let boundary = saved.durable_turn.unwrap().accepted_user_boundary.unwrap();
    assert_eq!(boundary, 301);
    let detail = rt.session_detail(id).unwrap();
    assert!(detail.transcript[boundary - 1]
        .text
        .ends_with("the interrupted request"));
    assert!(!rt.pending_continuations()[0].1.full_request);
}

#[tokio::test]
async fn a_very_long_cut_off_answer_is_sent_short_and_saved_whole() {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(Requests::default());
    let rt = chat(dir.path(), &requests, 200_000);
    let mut answer = scripted_assistant(&"again and again ".repeat(31_250));
    answer.stop_reason = StopReason::Length;
    // The reply is most of what the provider counted. It must not hide the chat.
    answer.usage.output = 125_000;
    answer.usage.total_tokens = 150_000;
    let rows = vec![Message::user_text("write"), Message::Assistant(answer)];
    let (id, _) = seeded_session(&rt, rows.clone());
    for prompt in ["one", "two"] {
        turn(&rt, id, prompt, "surface-web").await;
    }
    assert_eq!(bytes(&stored(&rt, id).messages[..2]), bytes(&rows));
    let requests = requests.0.lock().unwrap();
    let sent = bytes(&requests[0].messages[..2]);
    assert!(sent.len() < 17_000, "{}", sent.len());
    assert!(sent.contains("[Ocean left out 484000 characters of an answer"));
    assert_eq!(bytes(&requests[1].messages[..2]), sent);
}

async fn request_body(socket: &mut tokio::net::TcpStream) -> String {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    let mut reader = BufReader::new(socket);
    let mut length = 0;
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        let line = line.to_ascii_lowercase();
        if let Some(value) = line.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).await.unwrap();
    String::from_utf8(body).unwrap()
}

async fn respond(socket: &mut tokio::net::TcpStream, status: &str, body: &str) {
    use tokio::io::AsyncWriteExt;
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(head.as_bytes()).await.unwrap();
}

/// Claude refuses a request with more than 20 pictures when one of them has a
/// side over 3,000 pixels. Such a chat goes on without that one.
#[tokio::test]
async fn a_large_picture_among_many_does_not_end_a_chat() {
    /// The headers of two PNGs, 3024x1964 and 1280x800.
    const LARGE: &str = "iVBORw0KGgoAAAANSUhEUgAAC9AAAAesCAIAAAA=";
    const SCREENSHOT: &str = "iVBORw0KGgoAAAANSUhEUgAABQAAAAMgCAIAAAA=";
    let picture = |data: &str| Content::Image {
        data: data.into(),
        mime_type: "image/png".into(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let asked = log.clone();
    let server = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let body = request_body(&mut socket).await;
            let pictures = body.matches(r#""type":"image""#).count();
            let (status, reply) = if pictures > 20 && body.contains(LARGE) {
                let error = r#"{"type":"error","error":{"type":"invalid_request_error","message":"many-image requests: 3000 pixels"}}"#;
                ("400 Bad Request", error)
            } else {
                let answer = concat!(
                    r#"data: {"type":"message_start","message":{"usage":{"input_tokens":9}}}"#,
                    "\n\n",
                    r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
                    "\n\n",
                    r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"The goal."}}"#,
                    "\n\n",
                    r#"data: {"type":"content_block_stop","index":0}"#,
                    "\n\n",
                    r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}"#,
                    "\n\n",
                    r#"data: {"type":"message_stop"}"#,
                    "\n\n",
                );
                ("200 OK", answer)
            };
            respond(&mut socket, status, reply).await;
            asked.lock().unwrap().push((pictures, body));
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let mut route = provider_config(ProviderId::Anthropic, "claude-opus-5-6", true);
    route.selection.base_url = url;
    let mut rt = chat_on(route, dir.path(), &Arc::default(), 1_000_000);
    rt.test_turn_provider = None;
    let mut rows = vec![Message::User {
        content: vec![Content::text("Make it look like this."), picture(LARGE)],
        timestamp: 0,
    }];
    rows.extend(rounds(19, 1));
    for row in &mut rows {
        if let Message::ToolResult(result) = row {
            result.content.push(picture(SCREENSHOT));
        }
    }
    let (id, _) = seeded_session(&rt, rows.clone());
    turn(&rt, id, "20 pictures", "surface-web").await;
    let mut session = stored(&rt, id);
    let mut round = tool_round("read-19", 1);
    if let Message::ToolResult(result) = &mut round[1] {
        result.content.push(picture(SCREENSHOT));
    }
    session.messages.extend(round);
    session::save(&rt.config_dir, &session).unwrap();
    for prompt in ["21 pictures", "and again"] {
        turn(&rt, id, prompt, "surface-web").await;
    }
    let res = rt.compact_session(id).await.unwrap();
    assert!(res.ok, "{}", res.stderr);
    server.abort();

    let log = log.lock().unwrap();
    let sent: Vec<_> = log.iter().map(|(pictures, _)| *pictures).collect();
    assert_eq!(sent, [20, 20, 20, 20], "the large one, then the others");
    assert!(log[0].1.contains(LARGE));
    for (_, body) in &log[1..] {
        assert!(body.contains("[A picture of 3024x1964 pixels was here."));
    }
    let saved = stored(&rt, id);
    assert_eq!(bytes(&saved.messages[..rows.len()]), bytes(&rows));
}

/// Routes that never get saved reasoning back do not count it, so it hides
/// nothing. The estimate is compared with the request that is really built.
#[tokio::test]
async fn reasoning_that_is_never_sent_hides_no_message() {
    for (model, key, base) in [
        ("glm/glm-5.4", "OCEAN_GLM_API_KEY", "OCEAN_GLM_BASE_URL"),
        ("xai/grok-4.7", "XAI_API_KEY", "OCEAN_XAI_BASE_URL"),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let env = provider_env(&[("OCEAN_MODEL", model), (key, "fixture-key"), (base, &url)]);
        let dir = tempfile::tempdir().unwrap();
        let config = resolve_provider_config(&env).unwrap();
        let provider = config.selection.provider.clone();
        let rt = runtime_with_env(dir.path().into(), config, Some(env));
        let rows: Vec<_> = (0..20)
            .flat_map(|i| {
                [
                    Message::user_text(format!("question {i} {}", "q".repeat(4_000))),
                    reasoned_answer(provider.as_str(), "an answer", 100_000),
                ]
            })
            .collect();
        let (id, _) = seeded_session(&rt, rows.clone());

        let server = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let body = request_body(&mut socket).await;
            let reply = concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n",
            );
            respond(&mut socket, "200 OK", reply).await;
            serde_json::from_str::<serde_json::Value>(&body).unwrap()
        };
        let (body, ()) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            tokio::join!(server, turn(&rt, id, "and now?", "surface-web"))
        })
        .await
        .unwrap();

        // The system prompt, then every row.
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1 + rows.len() + 1, "{model}");
        assert!(!body.to_string().contains("rrrr"), "{model}");
        let built = serde_json::to_string(&messages[1..=rows.len()])
            .unwrap()
            .len()
            / 4;
        let mut sent = rows.clone();
        assert!(should_strip_assistant_thinking(&provider, "any"));
        strip_assistant_thinking_content(&mut sent);
        let estimated: usize = sent.iter().map(estimate_message_tokens).sum();
        assert!(
            (built..built * 5 / 4).contains(&estimated),
            "{model}: {estimated} estimated, {built} built"
        );
        let saved = stored(&rt, id);
        assert_eq!(bytes(&saved.messages[..rows.len()]), bytes(&rows));
    }
}

#[test]
fn a_chat_is_not_deleted_for_its_age() {
    let dir = tempfile::tempdir().unwrap();
    let rt = chat(dir.path(), &Arc::default(), 200_000);
    let (_, path) = seeded_session(&rt, vec![Message::user_text("long ago")]);
    backdate(&path, 200);
    assert_eq!(rt.session_file_gc(), 0);
    assert!(path.exists());
}

/// Two files of one session id, each with rows that the other lacks: an earlier
/// version could go on in the file that a changed folder had left behind.
struct TwoCopies {
    rt: AgentRuntime,
    id: SessionId,
    /// The newest copy. It has fewer rows.
    path: PathBuf,
    other: PathBuf,
    other_bytes: Vec<u8>,
    _dir: tempfile::TempDir,
}

impl TwoCopies {
    fn new(change: impl FnOnce(&mut session::Session)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let rt = chat(dir.path(), &Arc::default(), 200_000);
        let start = Message::user_text("start");
        let (id, path) = seeded_session(&rt, vec![start.clone(), Message::user_text("here")]);
        let mut newest = stored(&rt, id);
        newest.updated_ms += 1_000;
        change(&mut newest);
        session::save(dir.path(), &newest).unwrap();

        let mut rows = vec![start];
        rows.extend(rounds(100, 1));
        newest.messages = rows;
        newest.updated_ms -= 1_000;
        let other = session::sessions_dir(dir.path())
            .join("another-folder")
            .join(format!("{id}.json"));
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        let other_bytes = serde_json::to_vec(&newest).unwrap();
        std::fs::write(&other, &other_bytes).unwrap();
        Self {
            rt,
            id,
            path,
            other,
            other_bytes,
            _dir: dir,
        }
    }

    /// How many files there are in the two folders.
    fn files(&self) -> usize {
        [&self.path, &self.other]
            .map(|path| std::fs::read_dir(path.parent().unwrap()).unwrap().count())
            .iter()
            .sum()
    }

    /// The other copy is set aside whole, once, and is no session anymore.
    fn assert_kept(&self, rows: usize) {
        assert_eq!(stored(&self.rt, self.id).messages.len(), rows);
        let folder = self.other.parent().unwrap();
        let kept: Vec<_> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(kept.len(), 1, "{kept:?}");
        let name = kept[0].file_name().unwrap().to_str().unwrap();
        assert!(
            name.starts_with(&format!("{}.json.kept-", self.id)),
            "{name}"
        );
        assert_eq!(std::fs::read(&kept[0]).unwrap(), self.other_bytes);
        assert_eq!(self.rt.list_sessions(None).unwrap().len(), 1);
    }
}

#[tokio::test]
async fn a_second_copy_with_rows_of_its_own_is_kept() {
    let mut copies = TwoCopies::new(|_| {});
    copies.assert_kept(2);
    turn(&copies.rt, copies.id, "go on", "surface-web").await;
    copies.assert_kept(4);

    // A copy that cannot be read may hold anything.
    let aside = std::fs::read_dir(copies.other.parent().unwrap())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::remove_file(aside).unwrap();
    copies.other_bytes = b"{ not json".to_vec();
    std::fs::write(&copies.other, &copies.other_bytes).unwrap();
    copies.assert_kept(4);
}

#[test]
fn a_restart_keeps_a_second_copy_with_rows_of_its_own() {
    let copies = TwoCopies::new(|session| {
        AgentRuntime::mark_turn_started(
            session,
            RequestId::new_v4(),
            "here",
            None,
            None,
            false,
            None,
            None,
            None,
        );
    });
    // The sweep saves the newest copy without opening the session by its id.
    assert!(copies.rt.interrupt_unfinished_turns().is_empty());
    assert!(!copies.other.exists());
    copies.assert_kept(2);
    let status = stored(&copies.rt, copies.id).last_turn_status;
    assert_eq!(status.as_deref(), Some("interrupted"));
}

/// What a changed folder leaves behind when Ocean stops between the new file and
/// the removal of the old one.
#[test]
fn a_second_copy_that_adds_nothing_is_removed() {
    let copies = TwoCopies::new(|_| {});
    std::fs::copy(&copies.path, &copies.other).unwrap();
    let mut session = stored(&copies.rt, copies.id);
    assert_eq!(copies.files(), 1, "opening removes it");

    // Now in the folder that the session is not in.
    let _ = std::fs::rename(&copies.path, &copies.other);
    session.messages.push(Message::user_text("more"));
    session::save(&copies.rt.config_dir, &session).unwrap();
    assert_eq!(copies.files(), 1, "saving removes it");
    assert_eq!(stored(&copies.rt, copies.id).messages.len(), 3);
}

/// Everything that writes a session outside a model's turn.
#[tokio::test]
async fn no_other_writer_drops_a_row() {
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime(
        dir.path().to_path_buf(),
        provider_config(ProviderId::Fake, "fake-ok", false),
    );
    let mut rows = vec![Message::user_text("start")];
    rows.extend(rounds(150, 1));
    let (id, _) = seeded_session(&rt, rows.clone());
    turn(&rt, id, "go on", "room").await;
    let lease = rt.session_operation(id).await;
    assert!(rt
        .append_session_message_with_lease(&lease, "a note".into())
        .unwrap());
    rt.set_session_model_with_lease(&lease, "fake-ok".into(), "fake".into())
        .unwrap()
        .unwrap();
    assert!(rt.set_session_title_with_lease(&lease, "A title").unwrap());
    rt.record_turn_started_with_lease(&lease, RequestId::new_v4(), "cut short")
        .unwrap();
    drop(lease);
    assert!(rt.interrupt_unfinished_turns().is_empty());
    let (_, owed) = rt.pending_continuations().remove(0);
    let lease = rt.session_operation(id).await;
    assert!(rt
        .clear_pending_continuation_with_lease(&lease, owed.request_id, None)
        .unwrap());
    let saved = stored(&rt, id).messages;
    assert_eq!(saved.len(), rows.len() + 3);
    assert_eq!(bytes(&saved[..rows.len()]), bytes(&rows));
}
