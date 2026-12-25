//! A turn whose provider stops in the middle goes on with the next route.

use super::*;
use ocean_protocol::{AssistantMessageEvent, Context, Error, StopReason, StreamOptions, Usage};
use ocean_runtime::{
    jobs::{Job, JobHost},
    undo::UndoStore,
};
use serde_json::json;
use std::collections::VecDeque;
use std::sync::Mutex;

/// What a provider answers one request with, and its name.
type Reply = (
    &'static str,
    Vec<ocean_protocol::Result<AssistantMessageEvent>>,
);

/// Answers in the given order, and expects each request at the provider named.
#[derive(Default)]
struct Script {
    replies: Mutex<VecDeque<Reply>>,
    seen: Mutex<Vec<Context>>,
}

#[async_trait]
impl ocean_protocol::Provider for Script {
    async fn stream(
        &self,
        model: &Model,
        context: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
        let (provider, mut events) = self.replies.lock().unwrap().pop_front().expect("a reply");
        assert_eq!(model.provider, provider);
        self.seen.lock().unwrap().push(context.clone());
        for event in events.iter_mut().flatten() {
            if let AssistantMessageEvent::Done { message, .. } = event {
                message.provider = provider.into();
            }
        }
        if matches!(events[..], [Err(_)]) {
            return Err(events.remove(0).unwrap_err());
        }
        Ok(Box::pin(futures::stream::iter(events)))
    }
}

fn refused(provider: &'static str, status: u16, body: &str) -> Reply {
    let body = body.into();
    (provider, vec![Err(Error::ProviderError { status, body })])
}

fn answered(provider: &'static str, content: Vec<Content>, reason: StopReason) -> Reply {
    let mut message = scripted_assistant("");
    message.content = content;
    message.stop_reason = reason;
    message.usage = Usage {
        input: 100,
        output: 10,
        total_tokens: 110,
        ..Default::default()
    };
    (
        provider,
        vec![Ok(AssistantMessageEvent::Done { reason, message })],
    )
}

fn said(provider: &'static str, text: &str) -> Reply {
    answered(provider, vec![Content::text(text)], StopReason::Stop)
}

/// Thinks, says `text` and writes the file `name`.
fn wrote(provider: &'static str, text: &str, name: &str) -> Reply {
    let thinking = Content::Thinking {
        thinking: format!("private to {provider}"),
        thinking_signature: Some("signed".into()),
    };
    let call = Content::ToolCall {
        id: format!("call-{name}"),
        name: "write".into(),
        arguments: json!({"path": name, "content": "x\n"}),
        thought_signature: None,
    };
    let content = vec![thinking, Content::text(text), call];
    answered(provider, content, StopReason::ToolUse)
}

const SPENT: &str = r#"{"error":{"type":"usage_limit_reached"}}"#;
/// The provider asked first and the two after it.
const ROUTES: &str = "glm/glm-5.4, anthropic/claude-haiku-4-5";

struct Turn {
    runtime: AgentRuntime,
    script: Arc<Script>,
    request: PromptRequest,
    home: tempfile::TempDir,
}

impl Turn {
    /// A turn on DeepSeek whose requests get `replies`.
    fn new(replies: Vec<Reply>) -> Self {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().canonicalize().unwrap().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let env = provider_env(&[
            ("OCEAN_MODEL", "deepseek/deepseek-v4-pro"),
            ("OCEAN_PROVIDER_FALLBACK", ROUTES),
            ("DEEPSEEK_API_KEY", "deepseek"),
            ("OCEAN_GLM_API_KEY", "glm"),
            ("ANTHROPIC_API_KEY", "anthropic"),
        ]);
        let mut runtime = runtime_with_env(
            home.path().join("config"),
            resolve_provider_config(&env).unwrap(),
            Some(env),
        );
        let script = Arc::new(Script::default());
        script.replies.lock().unwrap().extend(replies);
        runtime.set_test_turn_provider(script.clone());
        let mut request = prompt_req("the task", Some(SessionId::new_v4()));
        request.cwd = project.display().to_string();
        Self {
            runtime,
            script,
            request,
            home,
        }
    }

    async fn run(&self, control: PromptControl) -> (PromptResponse, Vec<[String; 3]>) {
        let (sink, mut events) = mpsc::unbounded_channel();
        let control = control.with_event_sink(sink);
        let response = self.runtime.prompt(self.request.clone(), control).await;
        let moves = std::iter::from_fn(|| events.try_recv().ok()).filter_map(|event| match event {
            AgentEvent::ModelRerouted {
                requested,
                effective,
                reason,
                ..
            } => Some([requested, effective, reason]),
            _ => None,
        });
        let left = self.script.replies.lock().unwrap().len();
        assert_eq!(left, 0, "requests that never came: {}", response.stderr);
        (response, moves.collect())
    }

    fn session(&self) -> session::Session {
        let id = self.request.session_id.unwrap();
        session::load(&self.runtime.config_dir, id).unwrap()
    }
}

/// The first message goes along to the next provider, with its code.
#[tokio::test]
async fn a_moved_turn_has_its_starting_code_once() {
    let mut turn = Turn::new(vec![
        wrote("deepseek", "First.", "one.txt"),
        refused("deepseek", 429, SPENT),
        said("glm", "Done."),
    ]);
    turn.request.prompt = "Let may_pass say why.".into();
    let project = PathBuf::from(&turn.request.cwd);
    super::starting_pack::turn_on(&mut turn.runtime, &project);
    let (response, moves) = turn.run(PromptControl::yolo(true)).await;
    assert!(response.ok && moves.len() == 1, "{}", response.stderr);
    let seen = turn.script.seen.lock().unwrap();
    let packs: Vec<_> = seen.iter().map(super::starting_pack::packs_in).collect();
    assert_eq!(packs, [1, 1, 1]);
}

/// Round 3 is refused by two providers and answered by the third. Every record of
/// the turn reads as if one provider had done all of it.
#[tokio::test]
async fn a_refused_round_goes_to_the_third_route_with_the_finished_ones() {
    let mut turn = Turn::new(vec![
        wrote("deepseek", "First.", "one.txt"),
        wrote("deepseek", "Second.", "two.txt"),
        refused("deepseek", 429, SPENT),
        refused("glm", 402, "pay"),
        wrote("anthropic", "Third.", "three.txt"),
        said("anthropic", "Done."),
    ]);
    let home = turn.home.path().canonicalize().unwrap();
    let mut git = std::process::Command::new("git");
    let git = git.args(["init", "-q"]).current_dir(&turn.request.cwd);
    assert!(git.env("HOME", &home).status().unwrap().success());
    let config = turn.runtime.config_dir.clone();
    let store = UndoStore::open(&home.join("undo"), &home, &[config]).unwrap();
    turn.runtime = turn.runtime.with_undo(Some(store));

    let (response, moves) = turn.run(PromptControl::yolo(true)).await;
    assert!(response.ok, "{}", response.stderr);
    assert_eq!(response.stdout, "First.\nSecond.\nThird.\nDone.\n");
    let asked = || "deepseek-v4-pro".to_string();
    assert_eq!(
        moves,
        [
            [asked(), "glm-5.4".into(), "usage limit reached".into()],
            [asked(), "claude-haiku-4-5".into(), "no balance".into()],
        ]
    );
    assert_eq!(response.model_rounds, 4);
    let usage = &response.usage;
    assert_eq!(
        (usage.input, usage.output, usage.total_tokens),
        (400, 40, 440)
    );
    assert_eq!(usage.context_tokens, 110);
    assert_eq!(response.tool_activity.matches("write").count(), 3);

    let session = turn.session();
    let calls: Vec<_> = session
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult(result) => Some((&result.tool_call_id[..], result.is_error)),
            _ => None,
        })
        .collect();
    let ran = ["call-one.txt", "call-two.txt", "call-three.txt"].map(|call| (call, false));
    assert_eq!(calls, ran);
    assert_eq!(
        session.messages.len(),
        8,
        "one request, three rounds of two"
    );
    let record = session.durable_turn.as_ref().unwrap();
    assert_eq!(record.accepted_user_boundary, Some(1));
    assert_eq!(
        (session.model_rounds, session.last_turn_model_rounds),
        (4, Some(4))
    );
    assert_eq!(session.requested_model.as_deref(), Some("deepseek-v4-pro"));
    assert_eq!(session.reroute_reason.as_deref(), Some("no balance"));
    let finished = session.finished_route.as_deref();
    assert_eq!(finished, Some("anthropic/claude-haiku-4-5"));

    // One entry to take back, with the files of both providers.
    let changes = turn.runtime.session_changes(session.id).await.unwrap();
    let turns = changes.unwrap().turns;
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].files.len(), 3);

    let seen = turn.script.seen.lock().unwrap();
    for context in &seen[2..5] {
        let sent = serde_json::to_string(&context.messages).unwrap();
        assert_eq!(context.messages.len(), 5, "the same history for each route");
        assert_eq!(sent.matches("the task").count(), 1);
    }
    let private = |request: usize, provider: &str| {
        let sent = serde_json::to_string(&seen[request].messages).unwrap();
        sent.contains(&format!("private to {provider}"))
    };
    assert!(private(2, "deepseek"), "its own reasoning goes back");
    assert!(!private(3, "deepseek") && !private(4, "deepseek"));
    assert!(private(5, "anthropic") && !private(5, "deepseek"));
}

/// The chat says once that the turn moved, however often a Stop hook sends the
/// model on, as the clients heard it once.
#[tokio::test]
async fn a_move_is_said_once_when_stop_hooks_go_on() {
    let turn = Turn::new(vec![
        refused("deepseek", 429, SPENT),
        said("glm", "Done."),
        said("glm", "Again."),
        said("glm", "Again."),
        said("glm", "Again."),
        said("glm", "Again."),
    ]);
    let hook = turn.home.path().join("hook.sh");
    std::fs::write(
        &hook,
        "cat >/dev/null\nprintf '{\"decision\":\"block\",\"reason\":\"go on\"}\\n'\n",
    )
    .unwrap();
    std::fs::create_dir_all(&turn.runtime.config_dir).unwrap();
    write_stop_hook(&turn.runtime.config_dir, &hook, &[]);

    let (response, moves) = turn.run(PromptControl::yolo(true)).await;
    assert!(response.ok, "{}", response.stderr);
    assert_eq!(moves.len(), 1);
    let window = session::SessionWindow {
        limit: Some(99),
        ..Default::default()
    };
    let shown = session::session_window(turn.session(), window).transcript;
    let texts = |role: &str| -> Vec<&str> {
        let rows = shown.iter().filter(|row| row.role == role);
        let texts = rows.map(|row| row.text.as_str());
        texts.filter(|text| !text.is_empty()).collect()
    };
    let said = "deepseek-v4-pro: usage limit reached. The turn goes on with glm-5.4";
    let hook = "Hook `Stop#1` asked the model to go on";
    assert_eq!(
        texts(ocean_core::NOTICE_ROLE),
        [said, hook, hook, hook, hook]
    );
    assert_eq!(texts("user"), ["the task"]);
}

/// Hands out one note for each question, and keeps those that it hears were saved.
struct Jobs {
    notes: Mutex<VecDeque<Option<&'static str>>>,
    saved: Mutex<Vec<String>>,
}

fn notes(rows: &[Message]) -> Vec<String> {
    let notes = rows.iter().filter(|row| row.is_runtime_note());
    notes
        .map(|note| json!(note)["content"][0]["text"].to_string())
        .collect()
}

#[async_trait]
impl JobHost for Jobs {
    async fn create(
        &self,
        _: &str,
        _: &str,
        _: &std::path::Path,
    ) -> Result<Option<Box<dyn Job>>, String> {
        Ok(None)
    }

    async fn message_arrived(&self) {
        std::future::pending().await
    }

    async fn list(&self) -> Result<String, String> {
        Ok(String::new())
    }

    async fn stop(&self, _: &str, _: i64) -> Result<String, String> {
        Err("there is none".into())
    }

    async fn news(&self) -> Option<Message> {
        let note = self.notes.lock().unwrap().pop_front()??;
        Some(Message::runtime_note(note))
    }

    async fn saved(&self, rows: &[Message]) {
        self.saved.lock().unwrap().extend(notes(rows));
    }
}

/// What jobs say comes once and in order, whichever provider hears it.
#[tokio::test]
async fn a_turn_that_moves_keeps_every_result_of_its_jobs() {
    let turn = Turn::new(vec![
        wrote("deepseek", "First.", "one.txt"),
        refused("deepseek", 429, SPENT),
        refused("glm", 402, "pay"),
        wrote("anthropic", "Second.", "two.txt"),
        said("anthropic", "Done."),
    ]);
    let jobs = Arc::new(Jobs {
        // Before the request, in the refused round, at the start of both later runs
        // and between their rounds.
        notes: Mutex::new(
            ["job 1", "job 2", "job 3", "job 4", "job 5"]
                .map(Some)
                .into(),
        ),
        saved: Mutex::default(),
    });
    let control = PromptControl::yolo(true).with_jobs(Some(jobs.clone()));
    let (response, moves) = turn.run(control).await;
    assert!(response.ok, "{}", response.stderr);
    assert_eq!(response.stdout, "First.\nSecond.\nDone.\n");
    assert_eq!(moves.len(), 2);

    let told = [1, 2, 3, 4, 5].map(|n| format!("\"[Ocean runtime: job {n}]\""));
    let session = turn.session();
    assert_eq!(notes(&session.messages), told);
    assert_eq!(*jobs.saved.lock().unwrap(), told);
    let seen = turn.script.seen.lock().unwrap();
    let heard = seen.iter().map(|context| notes(&context.messages).len());
    assert_eq!(heard.collect::<Vec<_>>(), [1, 2, 3, 4, 5]);
}

/// The chat goes on where it last worked, not at the head of the list.
#[tokio::test]
async fn the_next_turn_moves_to_the_route_that_finished_the_last_one() {
    let turn = Turn::new(vec![
        refused("deepseek", 429, SPENT),
        refused("glm", 402, "pay"),
        said("anthropic", "One."),
        refused("deepseek", 429, SPENT),
        said("anthropic", "Two."),
    ]);
    // Both turns: each asserts at its end that all its requests came.
    let first = turn
        .runtime
        .prompt(turn.request.clone(), PromptControl::yolo(true));
    assert!(first.await.ok);
    let (second, _) = turn.run(PromptControl::yolo(true)).await;
    assert_eq!(second.stdout, "Two.\n");
}

/// Whoever asked for one model gets it or the refusal, also in the middle.
#[tokio::test]
async fn an_exact_model_is_not_replaced_in_the_middle_of_a_turn() {
    let turn = Turn::new(vec![
        wrote("deepseek", "First.", "one.txt"),
        refused("deepseek", 429, SPENT),
    ]);
    let control = PromptControl::yolo(true).with_exact_model(true);
    let (response, moves) = turn.run(control).await;
    assert_eq!((response.ok, response.code), (false, Some(429)));
    assert!(response.failure_message().starts_with("provider error: "));
    assert!(moves.is_empty());
    assert_eq!(
        (response.model_rounds, &response.stdout[..]),
        (1, "First.\n")
    );
}

/// A round that has shown some of its answer, or a request that no provider would
/// take, stays where it is.
#[tokio::test(start_paused = true)]
async fn a_round_that_showed_something_does_not_move() {
    let partial = || {
        let delta = AssistantMessageEvent::TextDelta {
            content_index: 0,
            delta: "half an".into(),
        };
        let body = "overloaded".into();
        let broken = Error::ProviderError { status: 503, body };
        ("deepseek", vec![Ok(delta), Err(broken)])
    };
    let declined = r#"{"error":{"code":"content_policy_violation"}}"#;
    for replies in [
        // Its own provider is asked once more, as before.
        vec![partial(), partial()],
        vec![refused("deepseek", 400, "bad request")],
        vec![refused("deepseek", 400, declined)],
    ] {
        let mut script = vec![wrote("deepseek", "First.", "one.txt")];
        script.extend(replies);
        let turn = Turn::new(script);
        let (response, moves) = turn.run(PromptControl::yolo(true)).await;
        assert!(!response.ok);
        assert!(moves.is_empty(), "{moves:?}");
    }
}

#[tokio::test]
async fn when_every_route_refuses_the_first_refusal_is_told_and_the_others_named() {
    let turn = Turn::new(vec![
        wrote("deepseek", "First.", "one.txt"),
        refused("deepseek", 429, SPENT),
        refused("glm", 402, "pay"),
        refused("anthropic", 401, "who?"),
    ]);
    let (response, moves) = turn.run(PromptControl::yolo(true)).await;
    assert_eq!((response.ok, response.code), (false, Some(429)));
    assert_eq!(moves.len(), 2);
    let told = response.terminal_error.unwrap();
    let first = "deepseek-v4-pro could not run (usage limit reached). provider error: ";
    assert!(told.starts_with(first), "{told}");
    let others = "Also refused: glm-5.4 (no balance), claude-haiku-4-5 (login rejected)";
    assert!(told.ends_with(others), "{told}");
    // The finished round is saved and paid for.
    assert_eq!((response.model_rounds, response.usage.input), (1, 100));
    assert_eq!(turn.session().messages.len(), 3);
}

/// A stand-in fails in its own way. The person asked for another model and has to know
/// why that one did not run.
#[tokio::test]
async fn a_failed_stand_in_does_not_hide_why_the_chosen_model_did_not_run() {
    let turn = Turn::new(vec![
        refused("deepseek", 429, SPENT),
        refused("glm", 400, "bad request"),
    ]);
    let (response, moves) = turn.run(PromptControl::yolo(true)).await;
    assert_eq!((response.ok, response.code), (false, Some(400)));
    assert_eq!(moves.len(), 1);
    let told = response.terminal_error.unwrap();
    let (first, then) = told.split_once('\n').unwrap();
    let asked = "deepseek-v4-pro could not run (usage limit reached). provider error: ";
    assert!(first.starts_with(asked), "{told}");
    assert!(
        then.starts_with("glm-5.4 went on and failed: provider error: "),
        "{told}"
    );
}

/// The next route may have a smaller window. The oldest messages are hidden from
/// it, and the last round and all that was asked in this turn are not.
#[tokio::test]
async fn a_smaller_window_gets_a_shorter_history() {
    let mut replies: Vec<_> = (0..12)
        .map(|round| wrote("deepseek", &"a".repeat(60_000), &format!("{round}.txt")))
        .collect();
    replies.extend([
        refused("deepseek", 429, SPENT),
        refused("glm", 402, "pay"),
        said("anthropic", "Done."),
    ]);
    let mut turn = Turn::new(replies);
    let old: Vec<_> = (0..12)
        .flat_map(|_| {
            let answer = scripted_assistant(&"a".repeat(60_000));
            [Message::user_text("q"), Message::Assistant(answer)]
        })
        .collect();
    let (id, _) = seeded_session(&turn.runtime, old);
    turn.request.session_id = Some(id);
    let inbox = Arc::new(ocean_runtime::SteeringInbox::new());
    let steered = ocean_runtime::SteeringMessage {
        id: "steer".into(),
        text: "also mind the tests".into(),
    };
    inbox.push(steered).unwrap();
    let control = PromptControl::yolo(true).with_steering(inbox);
    let (response, _) = turn.run(control).await;
    assert!(response.ok, "{}", response.stderr);

    let seen = turn.script.seen.lock().unwrap();
    let sent: Vec<_> = seen
        .iter()
        .map(|context| serde_json::to_string(&context.messages).unwrap())
        .collect();
    assert!(
        sent[12].len() > 1_400_000,
        "DeepSeek has room for all of it"
    );
    let last = &sent[14];
    assert!(last.len() < 400_000, "{}", last.len());
    for asked in ["the task", "also mind the tests", "[workspace: cwd "] {
        assert_eq!(last.matches(asked).count(), 1, "{asked}");
    }
    assert!(last.contains("call-11.txt"));
    // Nothing is deleted.
    assert_eq!(turn.session().messages.len(), 24 + 1 + 12 * 2 + 1 + 1);
}

/// An agent runs on its own model or says why it cannot.
#[tokio::test]
async fn an_agent_whose_model_is_missing_stops_with_that_reason() {
    let turn = Turn::new(Vec::new());
    let control = PromptControl::yolo(true).with_agent_model(Some("nobody/nothing".into()));
    let (response, moves) = turn.run(control).await;
    assert!(!response.ok && moves.is_empty());
    let why = response.failure_message();
    assert!(why.contains("nobody/nothing"), "{why}");
}

/// Saved reasoning goes back to the provider that wrote it and to no other.
#[test]
fn reasoning_belongs_to_one_provider() {
    let providers = [
        ProviderId::Anthropic,
        ProviderId::ClaudeCode,
        ProviderId::DeepSeek,
        ProviderId::KimiCoding,
        ProviderId::MiniMax,
        ProviderId::OpenAi,
        ProviderId::OpenAiChatGpt,
        ProviderId::OpenAiCodex,
    ];
    for reader in &providers {
        let kept: Vec<_> = providers
            .iter()
            .map(ProviderId::as_str)
            .filter(|writer| {
                let mut rows = [reasoned_answer(writer, "answer", 10)];
                strip_unsent_thinking(reader, None, &mut rows);
                matches!(&rows[0], Message::Assistant(row) if row.content.len() == 2)
            })
            .collect();
        let expected = match reader {
            // One vendor, with a key or with a plan.
            ProviderId::Anthropic | ProviderId::ClaudeCode => vec!["anthropic", "claude-code"],
            ProviderId::OpenAi | ProviderId::OpenAiChatGpt => vec!["openai", "openai-chatgpt"],
            reader => vec![reader.as_str()],
        };
        assert_eq!(kept, expected, "{reader:?}");
    }
}

/// One turn, three providers: every step is told once.
#[cfg(unix)]
#[tokio::test]
async fn a_turn_that_moves_tells_its_hooks_nothing_twice() {
    let turn = Turn::new(vec![
        refused("deepseek", 429, SPENT),
        wrote("glm", "First.", "one.txt"),
        refused("glm", 402, "pay"),
        wrote("anthropic", "Second.", "two.txt"),
        said("anthropic", "Done."),
    ]);
    let told = turn.home.path().join("told");
    let settings = [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "Stop",
    ]
    .map(|event| {
        format!(
            "[[hooks.{event}]]\ncommand = '/bin/sh'\nargs = ['-c', '(cat; echo) >> {}']\n",
            told.display()
        )
    });
    std::fs::create_dir_all(&turn.runtime.config_dir).unwrap();
    let file = turn.runtime.config_dir.join("ocean.toml");
    std::fs::write(file, settings.concat()).unwrap();

    let control =
        PromptControl::yolo(true).with_permission_mode(ocean_core::PermissionMode::SkipAll);
    let (response, moves) = turn.run(control).await;
    assert!(response.ok, "{}", response.stderr);
    assert_eq!(moves.len(), 2);
    let told: Vec<serde_json::Value> = std::fs::read_to_string(told)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let steps: Vec<_> = told
        .iter()
        .map(|told| {
            let field = |name: &str| told[name].as_str().unwrap_or_default();
            [
                field("hook_event_name"),
                field("tool_use_id"),
                field("model"),
            ]
        })
        .collect();
    assert_eq!(
        steps,
        [
            ["SessionStart", "", "deepseek-v4-pro"],
            ["UserPromptSubmit", "", "deepseek-v4-pro"],
            ["PreToolUse", "call-one.txt", "glm-5.4"],
            ["PostToolUse", "call-one.txt", "glm-5.4"],
            ["PreToolUse", "call-two.txt", "claude-haiku-4-5"],
            ["PostToolUse", "call-two.txt", "claude-haiku-4-5"],
            ["Stop", "", "claude-haiku-4-5"],
        ]
    );
    let cwd = &turn.request.cwd;
    for told in &told {
        assert_eq!(told["cwd"], json!(cwd));
        assert_eq!(told["permission_mode"], "bypassPermissions");
        assert_eq!(told["session_id"], json!(turn.request.session_id));
    }
    assert_eq!(told[1]["prompt"], "the task");
    assert_eq!(
        told[2]["tool_input"],
        json!({"path": "one.txt", "content": "x\n", "file_path": format!("{cwd}/one.txt")})
    );
    assert_eq!(told[3]["tool_name"], "Write");
    assert!(told[3]["tool_response"].is_string());
    assert_eq!(told[6]["last_assistant_message"], "Done.");
}
