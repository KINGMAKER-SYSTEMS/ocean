//! What the agent loop records, with a scripted model.

use async_trait::async_trait;
use futures::stream;
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Content, Context,
    Message, Model, Provider, StopReason, StreamOptions, Usage,
};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::artifacts::new_shared;
use crate::capability::SpillingTool;
use crate::tools::component::{ComponentWaitTool, COMPONENT_WAIT_REGISTRY};
use crate::tools::save::{save_all_and_move, Move};
use crate::tools::{
    bash::BashTool, default_tools, edit::EditTool, read::ReadTool, write::WriteTool,
};
use crate::types::{AgentConfig, AgentTool, AgentToolResult, ToolExecutionResult};
use crate::{run_agent, AgentError, ToolProgress};

/// Gives one reply per round. A reply without a tool call ends the turn.
struct Script(Mutex<VecDeque<Vec<Content>>>);

#[async_trait]
impl Provider for Script {
    async fn stream(
        &self,
        _: &Model,
        _: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        Ok(reply(
            lock(&self.0).pop_front().expect("one reply per round"),
        ))
    }
}

/// An outside program: it changes files with tools of its own.
struct Program(PathBuf);

#[async_trait]
impl Provider for Program {
    async fn stream(
        &self,
        _: &Model,
        _: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let mut program = tokio::process::Command::new("sh");
        let program = program.args(["-ec", "echo two > a.txt; echo new > b.txt"]);
        let status = program.current_dir(&self.0).status().await.unwrap();
        assert!(status.success());
        Ok(reply(vec![Content::text("done")]))
    }
}

fn reply(content: Vec<Content>) -> AssistantMessageEventStream {
    let calls = |part: &Content| matches!(part, Content::ToolCall { .. });
    let reason = match content.iter().any(calls) {
        true => StopReason::ToolUse,
        false => StopReason::Stop,
    };
    let message = AssistantMessage {
        content,
        api: "script".into(),
        provider: "script".into(),
        model: "script".into(),
        usage: Usage::default(),
        stop_reason: reason,
        error_message: None,
        native_run: None,
        timestamp: 0,
    };
    let done = AssistantMessageEvent::Done { reason, message };
    Box::pin(stream::iter([Ok(done)]))
}

fn call(id: &str, tool: &str, arguments: Value) -> Content {
    Content::ToolCall {
        id: id.into(),
        name: tool.into(),
        arguments,
        thought_signature: None,
    }
}

impl World {
    /// A turn in the project, in which the model gives these replies.
    fn config(&self, undo: Option<Arc<Recorder>>, replies: Vec<Vec<Content>>) -> AgentConfig {
        let cwd = || self.project.clone();
        let mut config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "")
            .with_provider(Arc::new(Script(Mutex::new(replies.into()))))
            .with_tools(vec![
                Arc::new(BashTool::for_cwd(cwd())),
                Arc::new(ReadTool::for_cwd(cwd())),
                Arc::new(WriteTool::for_cwd(cwd())),
                Arc::new(EditTool::for_cwd(cwd())),
            ]);
        config.undo = undo;
        config
    }

    /// The calls of `chat`: id, tool and changed files.
    async fn recorded(&self, chat: Uuid) -> Vec<(String, String, Vec<String>)> {
        self.store.settle().await;
        let mut recorded = Vec::new();
        for call in self.store.calls(chat).await.unwrap() {
            let files = changed(&call).await;
            recorded.push((call.record.call, call.record.tool, files));
        }
        recorded
    }
}

fn recorded(calls: &[(&str, &str, &[&str])]) -> Vec<(String, String, Vec<String>)> {
    let texts = |files: &[&str]| files.iter().map(|file| file.to_string()).collect();
    let calls = calls.iter();
    calls
        .map(|(id, tool, files)| (id.to_string(), tool.to_string(), texts(files)))
        .collect()
}

#[tokio::test]
async fn every_tool_that_may_write_is_recorded() {
    let world = World::new(&[("a.txt", "one\n"), ("b.txt", "one\n")]);
    let chat = Uuid::new_v4();
    let edit = json!({"path": "b.txt", "old_string": "one", "new_string": "two"});
    let replies = vec![
        vec![
            call("1", "bash", json!({"command": "echo two > a.txt; false"})),
            call("2", "read", json!({"path": "a.txt"})),
            call("3", "write", json!({"path": "c.txt", "content": "new\n"})),
        ],
        vec![
            call("4", "edit", edit),
            call("5", "bash", json!({"command": "rm a.txt"})),
            call("6", "bash", json!({"command": "cat b.txt"})),
            call("7", "no such tool", json!({})),
        ],
        vec![Content::text("done")],
    ];
    let config = world.config(Some(world.turn(chat)), replies);
    run_agent(&config, Message::user_text("go"), None)
        .await
        .unwrap();
    let expected = recorded(&[
        ("1", "bash", &["a.txt"]),
        ("3", "write", &["c.txt"]),
        ("4", "edit", &["b.txt"]),
        ("5", "bash", &["a.txt"]),
    ]);
    assert_eq!(world.recorded(chat).await, expected);
}

#[tokio::test]
async fn a_call_through_call_tool_is_recorded_as_the_tool_that_ran() {
    let world = World::new(&[("a.txt", "one\n")]);
    let chat = Uuid::new_v4();
    let write = json!({"path": "a.txt", "content": "two\n"});
    let replies = vec![
        vec![call(
            "1",
            "call_tool",
            json!({"name": "write", "arguments": write}),
        )],
        vec![Content::text("done")],
    ];
    let mut config = world
        .config(Some(world.turn(chat)), replies)
        .with_tool_discovery(true);
    let own: Vec<_> = config.tools.iter().map(|t| t.name().to_owned()).collect();
    let others = default_tools().into_iter();
    let others = others.filter(|tool| !own.iter().any(|name| name == tool.name()));
    config.tools.extend(others);
    assert!(config.tools.len() > 8);
    run_agent(&config, Message::user_text("go"), None)
        .await
        .unwrap();
    let expected = recorded(&[("1", "write", &["a.txt"])]);
    assert_eq!(world.recorded(chat).await, expected);
}

#[tokio::test]
async fn a_turn_that_only_reads_copies_nothing() {
    let world = World::new(&[("a.txt", "one\n")]);
    let replies = vec![
        vec![
            call("1", "read", json!({"path": "a.txt"})),
            call("2", "bash", json!({"command": "cat a.txt | head"})),
        ],
        vec![Content::text("done")],
    ];
    let config = world.config(Some(world.turn(Uuid::new_v4())), replies);
    run_agent(&config, Message::user_text("go"), None)
        .await
        .unwrap();
    world.store.settle().await;
    assert_eq!(world.store.repositories().unwrap().len(), 0);
}

#[tokio::test]
async fn a_turn_looks_the_same_with_and_without_a_recorder() {
    let world = World::new(&[("a.txt", "one\n")]);
    let mut turns = Vec::new();
    for undo in [None, Some(world.turn(Uuid::new_v4()))] {
        world.sh("git reset -q --hard && git clean -qfd");
        let replies = vec![
            vec![
                call("1", "bash", json!({"command": "echo two | tee a.txt"})),
                call("2", "write", json!({"path": "b.txt", "content": "new\n"})),
                call("3", "read", json!({"path": "b.txt"})),
            ],
            vec![Content::text("done")],
        ];
        let config = world.config(undo, replies);
        let (sender, mut events) = mpsc::unbounded_channel();
        let run = run_agent(&config, Message::user_text("go"), Some(sender)).await;
        let mut seen = format!("{:#?}\n", run.unwrap().messages);
        while let Ok(event) = events.try_recv() {
            seen += &format!("{event:#?}\n");
        }
        // Times differ.
        seen.retain(|c| !c.is_ascii_digit());
        turns.push(seen);
    }
    assert!(turns[0].contains("ToolExecutionEnd"));
    assert_eq!(turns[0], turns[1]);
}

#[tokio::test]
async fn what_changes_while_a_tool_only_waits_is_not_the_turns() {
    let writers = default_tools();
    let writers = writers.iter().filter(|tool| tool.writes_files());
    let writers: Vec<&str> = writers.map(|tool| tool.name()).collect();
    assert_eq!(writers, ["write", "edit", "bash"]);

    let world = World::new(&[("a.txt", "one\n"), ("b.txt", "one\n")]);
    let (chat, helper) = (Uuid::new_v4(), Uuid::new_v4());
    let replies = vec![
        vec![call("1", "component_wait", json!({"id": "form"}))],
        vec![Content::text("done")],
    ];
    let wait = ComponentWaitTool::for_session(Some(chat.to_string()));
    let config = world
        .config(Some(world.turn(chat)), replies)
        .with_tools(vec![Arc::new(SpillingTool::new(
            Arc::new(wait),
            new_shared(),
        ))]);
    let meanwhile = async {
        let form = (chat.to_string(), "form".to_string());
        let answer = loop {
            if let Some(answer) = lock(&COMPONENT_WAIT_REGISTRY.pending).remove(&form) {
                break answer;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        world.write("a.txt", "by hand\n");
        let work = || world.write("b.txt", "by the helper\n");
        let helped = world.call(helper, "bash", work).await.unwrap();
        assert_eq!(changed(&helped).await, ["b.txt"]);
        assert_eq!(helped.record.shared, BTreeMap::new());
        answer.send(json!({})).unwrap();
    };
    let run = run_agent(&config, Message::user_text("go"), None);
    let (run, ()) = tokio::join!(run, meanwhile);
    run.unwrap();
    assert_eq!(world.recorded(chat).await, []);
}

/// Names the file that it writes, while a person writes another one.
struct WatchedWrite {
    tool: &'static str,
    project: PathBuf,
}

#[async_trait]
impl AgentTool for WatchedWrite {
    fn name(&self) -> &str {
        self.tool
    }

    fn description(&self) -> &str {
        ""
    }

    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }

    async fn execute(&self, _: &str, _: Value) -> Result<AgentToolResult, String> {
        unreachable!("the loop calls `execute_reporting`")
    }

    async fn execute_reporting(
        &self,
        _: &str,
        _: Value,
        progress: ToolProgress,
    ) -> Result<ToolExecutionResult, String> {
        let named = self.project.join("named.txt");
        std::fs::write(&named, self.tool).unwrap();
        progress.wrote(&named);
        std::fs::write(self.project.join("other.txt"), "by hand").unwrap();
        Err("the next file could not be written".into())
    }
}

#[tokio::test]
async fn the_loop_passes_on_which_files_an_edit_tool_wrote_even_if_it_then_fails() {
    for tool in ["write", "edit", "hashline_edit", "ast_edit_apply", "lsp"] {
        let world = World::new(&[]);
        let chat = Uuid::new_v4();
        let replies = vec![
            vec![call("1", tool, json!({}))],
            vec![Content::text("done")],
        ];
        let project = world.project.clone();
        let config = world
            .config(Some(world.turn(chat)), replies)
            .with_tools(vec![Arc::new(WatchedWrite { tool, project })]);
        run_agent(&config, Message::user_text("go"), None)
            .await
            .unwrap();
        let expected = recorded(&[("1", tool, &["named.txt"])]);
        assert_eq!(world.recorded(chat).await, expected);
    }
}

/// Gives `a.txt` the name `sub/b.txt` as the language server's tool does.
struct Mover(PathBuf);

#[async_trait]
impl AgentTool for Mover {
    fn name(&self) -> &str {
        "lsp"
    }

    fn description(&self) -> &str {
        ""
    }

    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }

    async fn execute(&self, _: &str, _: Value) -> Result<AgentToolResult, String> {
        unreachable!("the loop calls `execute_reporting`")
    }

    async fn execute_reporting(
        &self,
        _: &str,
        _: Value,
        progress: ToolProgress,
    ) -> Result<ToolExecutionResult, String> {
        let [from, to] = ["a.txt", "sub/b.txt"].map(|name| self.0.join(name));
        let moved = Move::new(&from, &to).await?;
        save_all_and_move(Vec::new(), Some(moved), &progress).await?;
        Ok(ToolExecutionResult::plain(AgentToolResult::text("moved")))
    }
}

/// Without its old name in the record, taking the turn back would lose the file.
#[tokio::test]
async fn a_file_that_got_another_name_gets_the_old_one_back() {
    let world = World::new(&[("a.txt", "one\n")]);
    let chat = Uuid::new_v4();
    let replies = vec![
        vec![call("1", "lsp", json!({}))],
        vec![Content::text("done")],
    ];
    let config = world
        .config(Some(world.turn(chat)), replies)
        .with_tools(vec![Arc::new(Mover(world.project.clone()))]);
    run_agent(&config, Message::user_text("go"), None)
        .await
        .unwrap();
    let expected = recorded(&[("1", "lsp", &["a.txt", "sub/b.txt"])]);
    assert_eq!(world.recorded(chat).await, expected);
    assert!(!world.project.join("a.txt").exists());

    let calls = world.store.calls(chat).await.unwrap();
    world.undo(&calls.iter().collect::<Vec<_>>()).await;
    let text = std::fs::read_to_string(world.project.join("a.txt")).unwrap();
    assert_eq!(text, "one\n");
    assert!(!world.project.join("sub/b.txt").exists());
}

/// Asks a language server until it is dropped. Only a call that applies would write.
struct Question(tokio::sync::Notify);

#[async_trait]
impl AgentTool for Question {
    fn name(&self) -> &str {
        "lsp"
    }

    fn description(&self) -> &str {
        ""
    }

    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }

    fn writes_files_for(&self, args: &Value) -> bool {
        args["apply"] == true
    }

    async fn execute(&self, _: &str, _: Value) -> Result<AgentToolResult, String> {
        self.0.notify_one();
        std::future::pending().await
    }
}

/// Otherwise the call of another chat could not end before the server has answered.
#[tokio::test]
async fn a_question_that_takes_long_holds_up_no_other_chat() {
    let world = World::new(&[("a.txt", "one\n")]);
    let (asking, chat) = (Uuid::new_v4(), Uuid::new_v4());
    let question = Arc::new(Question(Default::default()));
    let replies = vec![vec![call("1", "lsp", json!({"action": "hover"}))]];
    let config = world
        .config(Some(world.turn(asking)), replies)
        .with_tools(vec![Arc::new(SpillingTool::new(
            question.clone(),
            new_shared(),
        ))]);
    let run = run_agent(&config, Message::user_text("go"), None);
    let work = async {
        question.0.notified().await;
        let command = || world.write("a.txt", "two\n");
        world.call(chat, "bash", command).await.unwrap()
    };
    let work = tokio::time::timeout(Duration::from_secs(20), work);
    let done = tokio::select! {
        _ = run => unreachable!("the question has no answer"),
        done = work => done.expect("the command has ended"),
    };
    assert_eq!(changed(&done).await, ["a.txt"]);
    assert_eq!(done.record.shared, BTreeMap::new());
    assert_eq!(world.recorded(asking).await, []);
}

#[tokio::test]
async fn a_tool_that_is_stopped_is_recorded() {
    let world = World::new(&[("a.txt", "one\n")]);
    let chat = Uuid::new_v4();
    let command = "echo two > a.txt; echo x > started; sleep 60";
    let replies = vec![vec![call("1", "bash", json!({"command": command}))]];
    let mut config = world.config(Some(world.turn(chat)), replies);
    let stop = CancellationToken::new();
    config.stream_options.cancel = Some(stop.clone());
    let stop_when_started = async {
        while !world.project.join("started").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        stop.cancel();
    };
    let run = run_agent(&config, Message::user_text("go"), None);
    let (run, ()) = tokio::join!(run, stop_when_started);
    assert!(matches!(run, Err(AgentError::Cancelled)));
    let expected = recorded(&[("1", "bash", &["a.txt", "started"])]);
    assert_eq!(world.recorded(chat).await, expected);
}

#[tokio::test]
async fn the_run_of_an_outside_program_is_one_call() {
    let world = World::new(&[("a.txt", "one\n")]);
    let chat = Uuid::new_v4();
    let mut config = world
        .config(Some(world.turn(chat)), Vec::new())
        .with_provider(Arc::new(Program(world.project.clone())));
    config.model = Model::openai_compat("cursor", "auto", "", 200_000, 16_384);
    config.model.api = "native-cli".into();
    run_agent(&config, Message::user_text("go"), None)
        .await
        .unwrap();
    let expected = recorded(&[("native-cli", "cursor", &["a.txt", "b.txt"])]);
    assert_eq!(world.recorded(chat).await, expected);
}
