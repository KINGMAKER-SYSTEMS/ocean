//! What a run tells its hooks about tool calls, and what they can do to one.

use std::{
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use futures::{stream, Stream};
use ocean_agent_sdk::turn_notes::hook_context;
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, Content, Context, Message, Model, Provider,
    StopReason, StreamOptions, Usage,
};
use ocean_runtime::{
    run_agent, AgentConfig, AgentError, AgentTool, AgentToolResult, BeforeTool, Concurrency,
    HookedCall, HookedResult, PermissionDecision, PermissionPolicy, ToolHooks,
};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

/// Calls the tools of each round in turn, and is done afterwards.
struct Script(Mutex<Vec<Vec<Content>>>);

#[async_trait]
impl Provider for Script {
    async fn stream(
        &self,
        _: &Model,
        _: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<
        Pin<Box<dyn Stream<Item = ocean_protocol::Result<AssistantMessageEvent>> + Send>>,
    > {
        let mut rounds = self.0.lock().unwrap();
        let (content, reason) = match rounds.is_empty() {
            true => (vec![Content::text("done")], StopReason::Stop),
            false => (rounds.remove(0), StopReason::ToolUse),
        };
        let message = AssistantMessage {
            content,
            api: "mock".into(),
            provider: "mock".into(),
            model: "mock".into(),
            usage: Usage::default(),
            stop_reason: reason,
            error_message: None,
            native_run: None,
            timestamp: 0,
        };
        let done = AssistantMessageEvent::Done { reason, message };
        Ok(Box::pin(stream::iter([Ok(done)])))
    }
}

type Log = Arc<Mutex<Vec<String>>>;

struct Tool {
    name: &'static str,
    log: Log,
}

#[async_trait]
impl AgentTool for Tool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "for a test"
    }
    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }
    fn concurrency(&self) -> Concurrency {
        match self.name {
            "look" => Concurrency::Shared,
            _ => Concurrency::Exclusive,
        }
    }
    fn permission_for(&self, args: &Value) -> Option<String> {
        args["starts"]
            .as_str()
            .map(|what| format!("act start {what}"))
    }
    fn explicit_permission_preview(&self, _: &Value) -> Result<Option<Value>, String> {
        Ok((self.name == "land").then(|| json!({"path": "a.rs"})))
    }
    async fn execute(&self, id: &str, _: Value) -> Result<AgentToolResult, String> {
        self.log.lock().unwrap().push(format!("run {id}"));
        match self.name {
            "fail" => Err("broken".into()),
            _ => Ok(AgentToolResult::text("result")),
        }
    }
}

#[derive(Default)]
struct Hooks {
    log: Log,
    /// Stops the run while it hears of a result.
    cancel: Option<CancellationToken>,
}

#[async_trait]
impl ToolHooks for Hooks {
    async fn before(&self, call: HookedCall<'_>) -> BeforeTool {
        let line = format!("before {} {}", call.id, call.args);
        self.log.lock().unwrap().push(line);
        let text = |name: &str| call.args[name].as_str().map(str::to_owned);
        BeforeTool {
            refusal: text("refuse"),
            ask: text("ask"),
            context: text("tell"),
        }
    }

    async fn after(&self, call: HookedCall<'_>, result: HookedResult<'_>) -> Option<String> {
        let text = result.content[0].as_text().unwrap();
        let line = format!("after {} {} {text}", call.id, result.is_error);
        self.log.lock().unwrap().push(line);
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
            return None;
        }
        call.args.get("tell").map(|_| "and after".into())
    }
}

struct Person(Log, PermissionDecision);

#[async_trait]
impl PermissionPolicy for Person {
    fn should_check(&self, _: &str, _: &Value, _: bool) -> bool {
        false
    }
    async fn check(&self, _: &str, _: &Value) -> PermissionDecision {
        panic!("nothing needs an ordinary approval")
    }
    async fn check_explicit(&self, tool: &str, action: &Value) -> PermissionDecision {
        self.0
            .lock()
            .unwrap()
            .push(format!("asked {tool} {action}"));
        self.1.clone()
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

struct Run {
    log: Vec<String>,
    /// The id, the text and whether it is an error, of each result.
    results: Vec<(String, String, bool)>,
}

async fn run(calls: Vec<Content>, person: PermissionDecision) -> Run {
    let log = Log::default();
    let names = ["look", "act", "fail", "land"];
    let tools = names.map(|name| {
        let log = log.clone();
        Arc::new(Tool { name, log }) as Arc<dyn AgentTool>
    });
    let mut config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
        .with_provider(Arc::new(Script(Mutex::new(vec![calls]))))
        .with_tools(tools.into())
        .with_permission(Arc::new(Person(log.clone(), person)));
    config.tool_hooks = Some(Arc::new(Hooks {
        log: log.clone(),
        cancel: None,
    }));
    let run = run_agent(&config, Message::user_text("go"), None);
    let run = run.await.unwrap();
    let results = run.messages.iter().filter_map(|message| match message {
        Message::ToolResult(result) => {
            let texts = result.content.iter().filter_map(Content::as_text);
            let text = texts.collect::<String>();
            Some((result.tool_call_id.clone(), text, result.is_error))
        }
        _ => None,
    });
    let results = results.collect();
    let log = std::mem::take(&mut *log.lock().unwrap());
    Run { log, results }
}

#[tokio::test]
async fn each_call_is_heard_once_before_and_once_after() {
    let calls = vec![
        call("1", "look", json!({"tell": "know this"})),
        call("2", "look", json!({})),
        call("3", "fail", json!({})),
        call("4", "act", json!({"refuse": "not here"})),
        // It does not exist, so no hook has to judge it.
        call("5", "invented", json!({})),
    ];
    let run = run(calls, PermissionDecision::Allow).await;
    let count = |line: &str| run.log.iter().filter(|other| *other == line).count();
    for line in [
        "before 1 {\"tell\":\"know this\"}",
        "before 2 {}",
        "run 1",
        "run 2",
        "after 1 false result",
        "after 2 false result",
        "before 3 {}",
        "run 3",
        "after 3 true tool error: broken",
        "before 4 {\"refuse\":\"not here\"}",
    ] {
        assert_eq!(count(line), 1, "{line} in {:?}", run.log);
    }
    assert_eq!(run.log.len(), 10, "{:?}", run.log);
    let result = |id: &str, text: &str, is_error| (id.to_owned(), text.to_owned(), is_error);
    assert_eq!(
        run.results[..4],
        [
            result("1", "result\nknow this\nand after", false),
            result("2", "result", false),
            result("3", "tool error: broken", true),
            result("4", "permission denied: not here", true),
        ]
    );
}

#[tokio::test]
async fn a_person_is_asked_once_about_exactly_what_will_happen() {
    let ask = || {
        vec![
            call("1", "act", json!({"ask": "sure?"})),
            // An allowance for one call says nothing about the next.
            call("2", "act", json!({"ask": "sure?", "hook": "mine"})),
            // The person hears what a call does that its arguments do not say.
            call("4", "act", json!({"ask": "sure?", "starts": "gopls"})),
            call("3", "land", json!({"ask": "sure?"})),
        ]
    };
    let allowed = run(ask(), PermissionDecision::AllowSession).await;
    let asked: Vec<_> = allowed
        .log
        .iter()
        .filter(|line| line.starts_with("asked") || line.starts_with("before 3"))
        .collect();
    assert_eq!(
        asked,
        [
            "asked act {\"ask\":\"sure?\",\"hook\":\"sure?\"}",
            "asked act {\"ask\":\"sure?\",\"hook\":\"mine\",\"hook_\":\"sure?\"}",
            "asked act start gopls {\"ask\":\"sure?\",\"hook\":\"sure?\",\"starts\":\"gopls\"}",
            // The tool shows more than its arguments, and so the hook sees it too.
            "before 3 {\"ask\":\"sure?\",\"path\":\"a.rs\"}",
            "asked land {\"hook\":\"sure?\",\"path\":\"a.rs\"}",
        ]
    );
    assert!(allowed.log.contains(&"run 3".to_owned()));

    let reason = "no".to_owned();
    let refused = run(ask(), PermissionDecision::Deny { reason }).await;
    assert!(!refused.log.iter().any(|line| line.starts_with("run")));
}

/// The work of a tool that has finished is not forgotten because of its hook.
#[tokio::test]
async fn a_result_is_kept_when_the_run_is_stopped_during_the_hook() {
    let log = Log::default();
    let cancel = CancellationToken::new();
    let tool = Tool {
        name: "act",
        log: log.clone(),
    };
    let calls = vec![vec![call("1", "act", json!({}))]];
    let mut config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
        .with_provider(Arc::new(Script(Mutex::new(calls))))
        .with_tools(vec![Arc::new(tool)]);
    config.stream_options.cancel = Some(cancel.clone());
    config.tool_hooks = Some(Arc::new(Hooks {
        log,
        cancel: Some(cancel),
    }));
    let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
    let run = run_agent(&config, Message::user_text("go"), Some(events));
    let run = tokio::time::timeout(Duration::from_secs(30), run).await;
    assert!(matches!(run.unwrap(), Err(AgentError::Cancelled)));
    let mut saved = Vec::new();
    while let Some(event) = received.recv().await {
        if let ocean_runtime::AgentEvent::TurnCheckpoint { messages, .. } = event {
            saved.extend(messages);
        }
    }
    let Some(Message::ToolResult(result)) = saved.last() else {
        panic!("{saved:?}");
    };
    assert_eq!(result.content[0].as_text(), Some("result"));
    assert!(!result.is_error);
}

/// Takes its time after every call and never says the same twice.
#[derive(Default)]
struct SlowHooks(Mutex<u32>);

#[async_trait]
impl ToolHooks for SlowHooks {
    async fn before(&self, _: HookedCall<'_>) -> BeforeTool {
        BeforeTool::default()
    }

    async fn after(&self, _: HookedCall<'_>, _: HookedResult<'_>) -> Option<String> {
        tokio::time::sleep(Duration::from_secs(11)).await;
        let mut heard = self.0.lock().unwrap();
        *heard += 1;
        Some(hook_context(&[format!("check {heard}")]))
    }
}

/// Otherwise a model that repeats itself would go on up to the limit of its rounds.
#[tokio::test(start_paused = true)]
async fn a_slow_hook_does_not_hide_that_a_model_repeats_itself() {
    let tool = Tool {
        name: "act",
        log: Log::default(),
    };
    let calls = vec![vec![call("1", "act", json!({}))]; 20];
    let hooks = Arc::new(SlowHooks::default());
    let mut config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "test")
        .with_provider(Arc::new(Script(Mutex::new(calls))))
        .with_tools(vec![Arc::new(tool)]);
    config.tool_hooks = Some(hooks.clone());
    let run = run_agent(&config, Message::user_text("go"), None);
    assert_eq!(run.await.unwrap().stop_reason, "repeat");
    assert_eq!(*hooks.0.lock().unwrap(), 6);
}
