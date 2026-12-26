//! What `/context`, `/rules` and `/handoff` read from the runtime.

use super::*;
use ocean_core::{
    CacheTokens, ContextBreakdown, DiffFile, FileChange, LineCounts, CONTINUATION_MARKER,
};
use ocean_protocol::AssistantMessageEvent;
use ocean_runtime::context_checkpoint::COMPACTED_NOTICE;

/// Answers each request with the next message.
struct Answers(std::sync::Mutex<std::collections::VecDeque<AssistantMessage>>);

#[async_trait]
impl ocean_protocol::Provider for Answers {
    async fn stream(
        &self,
        _: &Model,
        _: &ocean_protocol::Context,
        _: &ocean_protocol::StreamOptions,
    ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
        let message = self.0.lock().unwrap().pop_front().expect("another answer");
        Ok(Box::pin(futures::stream::iter(vec![Ok(
            AssistantMessageEvent::Done {
                reason: message.stop_reason,
                message,
            },
        )])))
    }
}

fn answer(content: Vec<Content>, usage: Usage) -> AssistantMessage {
    let tool_use = matches!(content.last(), Some(Content::ToolCall { .. }));
    AssistantMessage {
        content,
        usage,
        stop_reason: if tool_use {
            StopReason::ToolUse
        } else {
            StopReason::Stop
        },
        ..scripted_assistant("")
    }
}

fn call(id: &str, name: &str, arguments: Value) -> Content {
    Content::ToolCall {
        id: id.into(),
        name: name.into(),
        arguments,
        thought_signature: None,
    }
}

fn usage(prompt: u64, cached: u64, output: u64) -> Usage {
    Usage {
        input: prompt - cached,
        cache_read: cached,
        output,
        total_tokens: prompt + output,
        ..Usage::default()
    }
}

fn answering(config_dir: &Path, answers: Vec<AssistantMessage>) -> AgentRuntime {
    let mut rt = runtime(
        config_dir.to_path_buf(),
        provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
    );
    rt.state.write().unwrap().model.context_window = 200_000;
    rt.test_turn_provider = Some(TestCompactProvider(Arc::new(Answers(
        std::sync::Mutex::new(answers.into()),
    ))));
    rt
}

async fn turn(rt: &AgentRuntime, id: SessionId, cwd: &Path, prompt: &str) {
    let mut req = prompt_req(prompt, Some(id));
    req.cwd = cwd.display().to_string();
    req.client_type = Some("tui".into());
    let response = rt.prompt(req, PromptControl::yolo(true)).await;
    assert!(response.ok, "{prompt}: {}", response.stderr);
}

fn context_of(rt: &AgentRuntime, id: SessionId) -> Option<ContextBreakdown> {
    rt.session_detail(id).unwrap().context
}

fn parts_sum(record: &ContextBreakdown) -> u64 {
    let parts = &record.parts;
    parts.system + parts.rules + parts.tools + parts.conversation + parts.tool_use + parts.images
}

#[tokio::test]
async fn a_turn_records_what_filled_the_window_at_its_last_answer() {
    let config = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    std::fs::create_dir(work.path().join(".git")).unwrap();
    std::fs::write(work.path().join("AGENTS.md"), "r".repeat(60_000)).unwrap();
    std::fs::write(work.path().join("notes.txt"), "n".repeat(20_000)).unwrap();
    let rt = answering(
        config.path(),
        vec![
            answer(
                vec![call("c1", "read", serde_json::json!({"path": "notes.txt"}))],
                usage(30_000, 0, 40),
            ),
            answer(vec![Content::text("done")], usage(37_001, 29_000, 60)),
        ],
    );
    let id = SessionId::new_v4();
    turn(&rt, id, work.path(), "read the notes").await;

    let record = context_of(&rt, id).expect("the turn is measured");
    assert!(record.counted);
    assert_eq!((record.prompt_tokens, record.reply_tokens), (37_001, 60));
    assert_eq!(
        record.cache,
        Some(CacheTokens {
            read: 29_000,
            written: 0
        })
    );
    assert_eq!(record.context_window, 200_000);
    assert_eq!(parts_sum(&record), 37_001, "{record:?}");
    assert_eq!((record.messages_sent, record.messages_total), (3, 3));
    assert!(record.tools_offered > 0 && record.tools_offered <= record.tools_total);
    // 60,000 bytes of rules against 20,000 bytes read by a tool.
    let parts = &record.parts;
    assert!(parts.rules > parts.tool_use * 5 / 2, "{record:?}");
    assert!(parts.tool_use > parts.conversation * 5, "{record:?}");
    assert!(parts.system > 0 && parts.tools > 0, "{record:?}");

    // It is on the stored session, so another daemon process answers the same.
    let reopened = runtime(
        config.path().to_path_buf(),
        provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
    );
    assert_eq!(context_of(&reopened, id), Some(record));
}

/// `/rules` names the file that takes the place of a client's text, and
/// `/context` counts what a turn sends of it as rules. Ocean's own text is
/// neither a file nor a rule.
#[tokio::test]
async fn a_file_about_the_client_counts_as_rules() {
    let config = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let file = config.path().join("assistants/TUI/system.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let answers = (0..2).map(|_| answer(vec![Content::text("done")], usage(9_000, 0, 5)));
    let rt = answering(config.path(), answers.collect());
    let id = SessionId::new_v4();

    turn(&rt, id, work.path(), "hi").await;
    assert_eq!(context_of(&rt, id).unwrap().parts.rules, 0);
    assert_eq!(rt.rules_files(work.path(), Some("tui")).unwrap(), []);

    std::fs::write(&file, format!("\n{}\n", "f".repeat(60_000))).unwrap();
    turn(&rt, id, work.path(), "hi").await;
    let parts = context_of(&rt, id).unwrap().parts;
    assert!(parts.rules > parts.system, "{parts:?}");
    let listed = rt.rules_files(work.path(), Some("tui")).unwrap();
    let [listed] = listed.as_slice() else {
        panic!("one file, got {listed:?}");
    };
    assert_eq!(listed.path, file.display().to_string());
    assert_eq!((listed.bytes, listed.loaded_bytes), (60_002, 60_000));
    assert!(rt.rules_files(work.path(), None).unwrap().is_empty());
}

#[tokio::test]
async fn a_native_cli_turn_takes_the_record_away() {
    let config = tempfile::tempdir().unwrap();
    let rt = answering(
        config.path(),
        vec![
            answer(vec![Content::text("one")], usage(500, 0, 5)),
            answer(vec![Content::text("two")], usage(90_000, 0, 5)),
        ],
    );
    let id = SessionId::new_v4();
    turn(&rt, id, config.path(), "first").await;
    assert_eq!(context_of(&rt, id).unwrap().prompt_tokens, 500);

    {
        let model = &mut rt.state.write().unwrap().model;
        model.api = "native-cli".into();
        model.provider = "grok".into();
    }
    turn(&rt, id, config.path(), "second").await;
    assert_eq!(context_of(&rt, id), None);
}

#[tokio::test]
async fn compaction_counts_the_window_again() {
    let (rt, _) = compact_runtime(
        "compact-context",
        vec![AssistantMessageEvent::Done {
            reason: StopReason::Stop,
            message: scripted_assistant("a short summary"),
        }],
    );
    let messages: Vec<Message> = (0..6).map(|_| big_user(200)).collect();
    let (id, _) = seeded_session(&rt, messages.clone());
    let mut stored = session::load(&rt.config_dir, id).unwrap();
    let before = context_record::measured(
        &ocean_runtime::RequestMeasure {
            system_prompt: 4_000,
            tools: 2_000,
            messages: ocean_runtime::MessageSizes::of(&messages, true),
            messages_sent: 6,
            messages_total: 6,
            usage: usage(5_000, 1_000, 50),
            ..Default::default()
        },
        1_000,
        &rt.snapshot().model,
    );
    stored.context = Some(before.clone());
    session::save(&rt.config_dir, &stored).unwrap();

    assert!(rt.compact_session(id).await.unwrap().ok);
    let after = context_of(&rt, id).unwrap();
    assert!(!after.counted, "nobody has counted the new history");
    assert_eq!(after.cache, None);
    assert_eq!(after.parts.system, before.parts.system);
    assert_eq!(after.parts.tools, before.parts.tools);
    assert_eq!(after.parts.rules, before.parts.rules);
    assert!(
        after.parts.conversation < before.parts.conversation / 2,
        "{before:?} {after:?}"
    );
    assert_eq!(after.prompt_tokens, parts_sum(&after));
    let stored = session::load(&rt.config_dir, id).unwrap();
    assert_eq!(stored.messages.len(), 6);
    let read = stored.active_messages().len() as u64;
    assert!(read < 6);
    assert_eq!((after.messages_sent, after.messages_total), (read, read));
    let _ = std::fs::remove_dir_all(&rt.config_dir);
}

/// A record from a later version must not cost the user the session.
#[test]
fn an_unreadable_record_is_dropped() {
    let config = tempfile::tempdir().unwrap();
    let rt = answering(config.path(), vec![]);
    let (id, path) = seeded_session(&rt, vec![Message::user_text("hi")]);
    let mut stored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    stored["context"] = serde_json::json!({"measured_ms": "yesterday"});
    std::fs::write(&path, stored.to_string()).unwrap();
    let detail = rt.session_detail(id).unwrap();
    assert_eq!((detail.context, detail.turns), (None, 1));
}

pub(super) fn git(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("git runs");
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// A runtime, a Git workspace with one commit, and its folder guards.
fn workspace() -> (AgentRuntime, PathBuf, [tempfile::TempDir; 2]) {
    let config = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let root = work.path().canonicalize().unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/retry.rs"),
        "pub fn backoff(tries: u32) -> u64 {\n    2u64.pow(tries)\n}\n",
    )
    .unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "start"]);
    let rt = answering(config.path(), vec![]);
    (rt, root, [config, work])
}

fn seed(rt: &AgentRuntime, root: &Path, messages: Vec<Message>) -> SessionId {
    let mut session = session::Session::new(&rt.snapshot().model);
    session.bind_workspace(root);
    session.set_user_title("Fix the retry");
    session.messages = messages;
    session::save(&rt.config_dir, &session).unwrap();
    session.id
}

fn todo_result(text: &str) -> Message {
    Message::ToolResult(ocean_protocol::ToolResultMessage {
        tool_call_id: "t1".into(),
        tool_name: "todo".into(),
        content: vec![Content::text(text)],
        is_error: false,
        timestamp: 0,
    })
}

#[test]
fn a_handover_holds_what_the_next_session_needs() {
    let (rt, root, _guards) = workspace();
    let id = seed(
        &rt,
        &root,
        vec![
            Message::user_text("[TUI] Retry gives up too early.\nIt should wait longer."),
            Message::Assistant(scripted_assistant("Looking at it.")),
            todo_result("1 [x] find the cause\n2 [ ] add a test — Add test\n"),
            Message::runtime_note("3 more rounds."),
            Message::user_text(format!("[TUI] {CONTINUATION_MARKER}\nIt restarted.")),
            Message::user_text("[TUI] Also log each try"),
            Message::Assistant(scripted_assistant(&format!(
                "`backoff` in {}/src/retry.rs now doubles the wait.\n\
                 The old docs/retry.md said otherwise.",
                root.display()
            ))),
        ],
    );
    let changes = SessionDiff {
        files: vec![
            DiffFile {
                path: "src/retry.rs".into(),
                renamed_from: None,
                change: FileChange::Modified,
                by_session: true,
                lines: Some(LineCounts {
                    added: 3,
                    removed: 1,
                }),
                patch: String::new(),
                note: None,
            },
            DiffFile {
                path: "Cargo.lock".into(),
                renamed_from: None,
                change: FileChange::Added,
                by_session: false,
                lines: None,
                patch: String::new(),
                note: None,
            },
        ],
        notes: vec!["Left out: 2 older files.".into()],
        ..SessionDiff::default()
    };
    let written = rt
        .write_handoff(id, Some("write the test first"), &changes)
        .unwrap()
        .expect("the session exists");
    assert_eq!(written.git_branch.as_deref(), Some("main"));
    assert!(written.outdated.is_empty());

    let file = PathBuf::from(&written.path);
    assert_eq!(file.parent(), Some(root.join(".ocean/handoffs").as_path()));
    let text = std::fs::read_to_string(&file).unwrap();
    let commit = git(&root, &["rev-parse", "--short", "HEAD"]);
    for expected in [
        "# Handover: Fix the retry\n",
        &format!("by session {id} in {} on main at {commit}.", root.display()),
        "## Next\n\nwrite the test first\n",
        "## Open tasks\n\n- add a test — Add test\n",
        "- src/retry.rs (changed, +3 -1)\n",
        "Changed since it started, but not among its recorded edits:\n\n- Cargo.lock (new)\n\n\
         Left out: 2 older files.\n",
        "> Retry gives up too early.\n> It should wait longer.\n\n> Also log each try\n",
        "## Last answer\n\n`backoff` in src/retry.rs now doubles the wait.\n",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    for absent in [
        "[TUI]",
        "find the cause",
        "Looking at it",
        "still working",
        "more rounds",
        "restart",
    ] {
        assert!(!text.contains(absent), "unexpected {absent:?} in:\n{text}");
    }
    assert_eq!(git(&root, &["status", "--porcelain"]), "", "Git ignores it");
}

#[test]
fn opening_a_handover_says_what_no_longer_holds() {
    let (rt, root, _guards) = workspace();
    assert_eq!(rt.latest_handoff(&root).unwrap(), None);
    let id = seed(
        &rt,
        &root,
        vec![
            Message::user_text("fix it"),
            Message::Assistant(scripted_assistant(
                "The wait is computed by `backoff` in src/retry.rs.\n\
                 The limits are in src/limits.rs next to it.\n\
                 `missing` in src/retry.rs was never there.",
            )),
        ],
    );
    std::fs::write(root.join("src/limits.rs"), "pub const MAX: u32 = 5;\n").unwrap();
    let written = rt
        .write_handoff(id, None, &SessionDiff::default())
        .unwrap()
        .unwrap();

    // Asked from a folder below the root, and with nothing changed since.
    let opened = rt.latest_handoff(&root.join("src")).unwrap().unwrap();
    assert_eq!(opened.path, written.path);
    assert_eq!(
        (&*opened.title, &*written.title),
        ("Fix the retry", "Fix the retry")
    );
    assert_eq!(opened.outdated, Vec::<String>::new());

    std::fs::write(
        root.join("src/retry.rs"),
        "pub fn backoff(tries: u32, base: u64) -> u64 {\n    base * 2u64.pow(tries)\n}\n",
    )
    .unwrap();
    std::fs::remove_file(root.join("src/limits.rs")).unwrap();
    assert_eq!(
        rt.latest_handoff(&root).unwrap().unwrap().outdated,
        [
            "The wait is computed by `backoff` in src/retry.rs.",
            "The limits are in src/limits.rs next to it.",
        ]
    );

    // Whoever wrote it need not have been a session of this daemon.
    let text = std::fs::read_to_string(&written.path).unwrap();
    let text = text.replace(&id.to_string(), "by-hand");
    std::fs::write(&written.path, text.replace("# Handover: Fix", "## Fix")).unwrap();
    let opened = rt.latest_handoff(&root).unwrap().unwrap();
    assert_eq!(
        (opened.path, &*opened.title),
        (written.path, "Fix the retry")
    );
}

/// Nobody can check what a claim says of a file whose disk does not answer.
#[test]
fn a_silent_disk_that_a_claim_names_holds_up_no_handover() {
    let (rt, root, _guards) = workspace();
    let dead = root.join("dead-claims");
    std::fs::create_dir(&dead).unwrap();
    std::fs::write(dead.join("far.rs"), "").unwrap();
    // The other file is outside the folder, where nobody looks.
    let outside = root.with_file_name("dead-claims-outside/far.md");
    let said = format!(
        "The far limits are in dead-claims/far.rs.\nThe notes are in {}.\n\
         The wait is computed by `backoff` in src/retry.rs.",
        outside.display()
    );
    let said = Message::Assistant(scripted_assistant(&said));
    let id = seed(&rt, &root, vec![Message::user_text("fix it"), said]);
    let claims_far = |path: &str| {
        let text = std::fs::read_to_string(path).unwrap();
        text.matches("The far limits").count() == 2
    };
    let write = || rt.write_handoff(id, None, &SessionDiff::default());
    let before = write().unwrap().unwrap();
    assert!(claims_far(&before.path), "in the text and as a claim");

    let disk = crate::dead_disk::DeadDisk::with("/dead-claims");
    std::fs::remove_file(root.join("src/retry.rs")).unwrap();
    let opened = rt.latest_handoff(&root).unwrap().unwrap();
    assert_eq!(opened.path, before.path);
    let gone = "The wait is computed by `backoff` in src/retry.rs.";
    assert_eq!(opened.outdated, [gone]);
    let written = write().unwrap().unwrap();
    assert!(!claims_far(&written.path));
    assert_eq!(disk.looks().0, 1, "it is asked once, and never outside");
}

#[test]
fn a_long_session_hands_over_a_short_file() {
    let (rt, root, _guards) = workspace();
    let mut messages = vec![Message::user_text(format!("first {}", "a".repeat(9_000)))];
    for n in 0..200 {
        messages.push(Message::user_text(format!(
            "request {n} {}",
            "b".repeat(300)
        )));
    }
    messages.push(Message::Assistant(scripted_assistant(&"é".repeat(9_000))));
    let id = seed(&rt, &root, messages);
    let written = rt
        .write_handoff(id, None, &SessionDiff::default())
        .unwrap()
        .unwrap();
    let text = std::fs::read_to_string(written.path).unwrap();
    assert!(text.len() < 12_000, "{} bytes", text.len());
    assert!(text.contains("> first aaa"));
    assert!(!text.contains("request 100 ") && text.contains("> request 199 "));
    assert!(text.contains(" more, left out here)"));
}

#[tokio::test]
async fn a_compacted_session_hands_over_its_summary() {
    let (rt, root, _guards) = workspace();
    let id = seed(
        &rt,
        &root,
        vec![
            Message::user_text(COMPACTED_NOTICE),
            Message::Assistant(scripted_assistant("They chose exponential waits.")),
            Message::user_text("go on"),
        ],
    );
    let written = rt
        .write_handoff(id, None, &SessionDiff::default())
        .unwrap()
        .unwrap();
    let text = std::fs::read_to_string(written.path).unwrap();
    assert!(text.contains("## Summary of the earlier part\n\nThey chose exponential waits.\n"));
    assert!(text.contains("## What the user asked for\n\n> go on\n"));
    assert!(!text.contains(COMPACTED_NOTICE));
    assert!(!text.contains("## Last answer"), "{text}");

    // Now the rows stay, and the summary is kept beside them.
    let mut stored = session::load(&rt.config_dir, id).unwrap();
    stored.messages = vec![
        Message::user_text("start"),
        Message::Assistant(scripted_assistant("An early answer.")),
        Message::user_text("go on"),
    ];
    let mut history = ocean_runtime::context_checkpoint::ContextHistory::default();
    let heading = |_| "[a summary]".into();
    history.compact(3, 2, heading, None, "They started.");
    stored.context_history = Some(history);
    session::save(&rt.config_dir, &stored).unwrap();
    let text = handover(&rt, id);
    assert!(text.contains("## Summary of the earlier part\n\nThey started.\n"));
    assert!(text.contains("> start\n\n> go on\n"), "{text}");
}

/// The next session would read "Added x." and do again what the user took back.
#[test]
fn a_handover_names_what_an_undo_changed_after_the_last_answer() {
    let (rt, root, _guards) = workspace();
    let answer = Message::Assistant(scripted_assistant("Added x."));
    let id = seed(&rt, &root, vec![Message::user_text("add x"), answer]);
    assert!(!handover(&rt, id).contains("undo"));

    let mut stored = session::load(&rt.config_dir, id).unwrap();
    stored.note_undone(["src/x.rs".to_string()]);
    session::save(&rt.config_dir, &stored).unwrap();
    let section = "## Changed by an undo since the last answer\n\n\"src/x.rs\"\n";
    let text = handover(&rt, id);
    assert!(text.contains(section), "{text}");

    // The next request tells the model, but somebody stops it before it answers.
    let note = stored.next_undone_block();
    stored
        .messages
        .push(Message::user_text(format!("[TUI] {note}now y")));
    session::save(&rt.config_dir, &stored).unwrap();
    let text = handover(&rt, id);
    assert!(text.contains(section), "{text}");
    assert!(text.contains("> now y\n"), "{text}");

    // The model works on for so long that this request is summarised as well.
    let mut history = ocean_runtime::context_checkpoint::ContextHistory::default();
    let request = stored.messages.last().cloned();
    history.compact(3, 3, |_| "[a summary]".into(), request, "They want y.");
    stored.context_history = Some(history);
    session::save(&rt.config_dir, &stored).unwrap();
    let text = handover(&rt, id);
    assert!(text.contains(section), "{text}");

    let answer = Message::Assistant(scripted_assistant("Added y."));
    stored.messages.push(answer);
    // Somebody's own words are no note, even if they quote one.
    let quoted = format!("[TUI] What does this mean?\n{note}");
    stored.messages.push(Message::user_text(quoted));
    session::save(&rt.config_dir, &stored).unwrap();
    let text = handover(&rt, id);
    assert!(!text.contains("## Changed by an undo"), "{text}");
}

fn handover(rt: &AgentRuntime, id: SessionId) -> String {
    let written = rt.write_handoff(id, None, &SessionDiff::default());
    std::fs::read_to_string(written.unwrap().unwrap().path).unwrap()
}

const ROWS_GONE: &str =
    "(Older messages are no longer stored, so earlier requests may be missing.)";

/// Earlier versions could leave an answer first, which summarises nothing.
#[test]
fn a_cut_history_is_not_taken_for_a_summary() {
    let (rt, root, _guards) = workspace();
    let id = seed(&rt, &root, vec![]);
    let mut stored = session::load(&rt.config_dir, id).unwrap();
    stored.messages = (101..301)
        .map(|n| match n % 2 {
            0 => Message::user_text(format!("request {n}")),
            _ => Message::Assistant(scripted_assistant(&format!("answer {n}"))),
        })
        .collect();
    stored.rows_dropped = true;
    // This turn ended before its request was among the rows.
    let request = RequestId::new_v4();
    AgentRuntime::mark_turn_started(
        &mut stored,
        request,
        "and the docs",
        None,
        Default::default(),
    );
    stored.durable_turn.as_mut().unwrap().started_ms += 1;
    session::save(&rt.config_dir, &stored).unwrap();

    let text = handover(&rt, id);
    assert!(!text.contains("Summary of the earlier part"), "{text}");
    let asked = format!("## What the user asked for\n\n{ROWS_GONE}\n\n> request 102\n");
    assert!(text.contains(&asked), "{text}");
    assert!(text.contains("> request 300\n\n> and the docs\n"), "{text}");
    assert!(text.contains("## Last answer\n\nanswer 299\n"), "{text}");
}

#[tokio::test]
async fn a_long_turn_keeps_its_request_and_its_edits() {
    let (mut rt, root, guards) = workspace();
    let write = |path: String| {
        let arguments = serde_json::json!({"path": path, "content": "text\n"});
        answer(vec![call("c", "write", arguments)], Usage::default())
    };
    let mut answers = vec![write("early.txt".into())];
    answers.extend((0..120).map(|n| write(format!("log/{n}.txt"))));
    answers.extend([scripted_assistant("done"), scripted_assistant("one more")]);
    rt.test_turn_provider = answering(guards[0].path(), answers).test_turn_provider;
    let summary = vec![scripted_assistant("Files were written.")];
    rt.test_compact_provider = answering(guards[0].path(), summary).test_turn_provider;

    let id = SessionId::new_v4();
    let ask = |prompt: &str, cwd: PathBuf| {
        let mut req = prompt_req(prompt, Some(id));
        req.request_id = Some(RequestId::new_v4());
        req.cwd = cwd.display().to_string();
        req.max_turns = Some(150);
        rt.prompt(req, PromptControl::yolo(true))
    };
    let response = ask("write early.txt and the logs", root.join("src")).await;
    assert!(response.ok, "{}", response.stderr);
    let rows = || session::load(&rt.config_dir, id).unwrap().messages;
    assert_eq!(rows().len(), 1 + 2 * 121 + 1);
    assert!(matches!(rows()[0], Message::User { .. }));
    let text = handover(&rt, id);
    assert!(
        text.contains("the user asked for\n\n> write early.txt and the logs\n"),
        "{text}"
    );
    assert!(!text.contains("Summary of the earlier part"), "{text}");

    // The record and the rows say what was written, and in which folder.
    let assert_edits = async || {
        let work = rt.session_work(id).await.unwrap().unwrap();
        assert_eq!((work.edits.len(), work.edits_incomplete), (121, false));
        for path in ["src/early.txt", "src/log/119.txt"] {
            let edits = &work.edits[&root.join(path)];
            assert_eq!((edits.count, edits.stored.len()), (1, 1), "{path}");
        }
    };
    assert_edits().await;
    let response = ask("go on", root.clone()).await;
    assert!(response.ok, "{}", response.stderr);

    let before = rows().len();
    let compacted = rt.compact_session(id).await.unwrap();
    assert!(compacted.ok, "{}", compacted.stderr);
    assert!(compacted.elided_messages > 0, "{}", compacted.stderr);
    assert_eq!(rows().len(), before);
    assert_edits().await;
    let text = handover(&rt, id);
    assert!(
        text.contains("the user asked for\n\n> write early.txt and the logs\n\n> go on\n"),
        "{text}"
    );
    assert!(
        text.contains("## Summary of the earlier part\n\nFiles were written.\n"),
        "{text}"
    );
}

#[test]
fn a_handover_is_refused_when_it_would_be_empty_wrong_or_public() {
    let (rt, root, _guards) = workspace();
    let changes = SessionDiff::default();
    assert_eq!(
        rt.write_handoff(SessionId::new_v4(), None, &changes)
            .unwrap(),
        None
    );
    let refusal = |id| {
        *rt.write_handoff(id, None, &changes)
            .unwrap_err()
            .downcast_ref::<HandoffError>()
            .expect("a refusal")
    };
    assert_eq!(
        refusal(seed(&rt, &root, vec![])),
        HandoffError::NothingAsked
    );

    let asked = vec![Message::user_text("hi")];
    let room = seed(&rt, &root, asked.clone());
    let mut stored = session::load(&rt.config_dir, room).unwrap();
    stored.room_session = true;
    session::save(&rt.config_dir, &stored).unwrap();
    assert_eq!(refusal(room), HandoffError::RoomSession);

    let moved = seed(&rt, &root, asked);
    let mut stored = session::load(&rt.config_dir, moved).unwrap();
    let gone = root.join("gone");
    stored.workspace_root = Some(gone.display().to_string());
    session::save(&rt.config_dir, &stored).unwrap();
    assert_eq!(refusal(moved), HandoffError::NoFolder);
    assert!(!gone.exists(), "a lost folder is not made again");
}
