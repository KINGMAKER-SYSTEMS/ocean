//! Tool search through `call_tool`: the tool list stays the same, a search result
//! holds the definitions, and everything but the saved row sees the tool that runs.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Content, Context,
    Message, Model, Provider, StopReason, StreamOptions, ToolResultMessage, Usage,
};
use ocean_runtime::{
    run_agent_with_history, AgentConfig, AgentEvent, AgentTool, AgentToolResult,
    PermissionDecision, PermissionPolicy,
};
use serde_json::{json, Value};

/// Gives one reply per round, keeps what it was sent.
struct Script {
    replies: Mutex<VecDeque<Vec<Content>>>,
    requests: Mutex<Vec<Context>>,
}

#[async_trait]
impl Provider for Script {
    async fn stream(
        &self,
        model: &Model,
        context: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        self.requests.lock().unwrap().push(context.clone());
        let content = self.replies.lock().unwrap().pop_front().expect("a reply");
        let calls = |part: &Content| matches!(part, Content::ToolCall { .. });
        let reason = match content.iter().any(calls) {
            true => StopReason::ToolUse,
            false => StopReason::Stop,
        };
        let message = AssistantMessage {
            content,
            api: model.api.clone(),
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: Usage::default(),
            stop_reason: reason,
            error_message: None,
            native_run: None,
            timestamp: 0,
        };
        let done = AssistantMessageEvent::Done { reason, message };
        Ok(Box::pin(futures::stream::iter([Ok(done)])))
    }
}

type Log = Arc<Mutex<Vec<(String, Value)>>>;

/// Notes its calls. It needs permission and the argument `path`.
#[derive(Clone)]
struct Fixture {
    name: String,
    description: String,
    /// Bytes of a result.
    output: usize,
    ran: Log,
}

#[async_trait]
impl AgentTool for Fixture {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        &self.description
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"path": {"type": "string"}, "line": {"type": "integer"}},
            "required": ["path"]
        })
    }
    fn requires_permission(&self) -> bool {
        true
    }
    async fn execute(&self, _: &str, args: Value) -> Result<AgentToolResult, String> {
        self.ran.lock().unwrap().push((self.name.clone(), args));
        let text = format!("{} ran. {}", self.name, "x".repeat(self.output));
        Ok(AgentToolResult::text(text))
    }
}

/// Notes what it is asked.
struct Asked {
    log: Log,
    answer: PermissionDecision,
}

#[async_trait]
impl PermissionPolicy for Asked {
    fn should_check(&self, _: &str, _: &Value, needed: bool) -> bool {
        needed
    }
    async fn check(&self, tool: &str, args: &Value) -> PermissionDecision {
        let asked = (tool.to_owned(), args.clone());
        self.log.lock().unwrap().push(asked);
        self.answer.clone()
    }
}

/// A chat whose tools are `read`, `lookup` and eight others.
struct Chat {
    model: Model,
    tools: Vec<Fixture>,
    max_turns: u32,
    answer: PermissionDecision,
    ran: Log,
    asked: Log,
    rows: Vec<Message>,
    events: Vec<AgentEvent>,
}

impl Chat {
    fn new() -> Self {
        let ran = Log::default();
        let names = ["read", "lookup"].map(str::to_owned).into_iter();
        let names = names.chain((0..8).map(|i| format!("filler_{i}")));
        let tools = names.map(|name| Fixture {
            description: format!("About {name}"),
            name,
            output: 0,
            ran: ran.clone(),
        });
        Self {
            model: Model::anthropic_claude_sonnet_4_6(),
            tools: tools.collect(),
            max_turns: 8,
            answer: PermissionDecision::Allow,
            ran,
            asked: Log::default(),
            rows: Vec::new(),
            events: Vec::new(),
        }
    }

    /// One turn in which the model gives these replies, then ends. Returns what it
    /// was sent in each round.
    async fn turn(&mut self, mut replies: Vec<Vec<Content>>) -> Vec<Context> {
        replies.push(vec![Content::text("done")]);
        let script = Arc::new(Script {
            replies: Mutex::new(replies.into()),
            requests: Mutex::default(),
        });
        let tools = self.tools.iter().cloned();
        let mut config = AgentConfig::new(self.model.clone(), "system")
            .with_provider(script.clone())
            .with_tools(tools.map(|tool| Arc::new(tool) as _).collect())
            .with_tool_discovery(true)
            .with_max_turns(self.max_turns);
        config.permission = Arc::new(Asked {
            log: self.asked.clone(),
            answer: self.answer.clone(),
        });
        self.rows.push(Message::user_text("go"));
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        let run = run_agent_with_history(&config, self.rows.clone(), Some(sender));
        self.rows = run.await.unwrap().messages;
        while let Ok(event) = events.try_recv() {
            self.events.push(event);
        }
        let requests = script.requests.lock().unwrap();
        requests.clone()
    }

    fn row(&self, id: &str) -> &ToolResultMessage {
        let mut rows = self.rows.iter().rev();
        rows.find_map(|row| match row {
            Message::ToolResult(result) if result.tool_call_id == id => Some(result),
            _ => None,
        })
        .unwrap()
    }

    /// The text of a refused call.
    fn error(&self, id: &str) -> &str {
        let row = self.row(id);
        assert!(row.is_error, "{row:?}");
        row.content[0].as_text().unwrap()
    }

    fn found(&self, id: &str) -> Value {
        serde_json::from_str(self.row(id).content[0].as_text().unwrap()).unwrap()
    }

    fn ran(&self) -> Vec<(String, Value)> {
        self.ran.lock().unwrap().clone()
    }
}

fn call(id: &str, tool: &str, arguments: Value) -> Content {
    Content::ToolCall {
        id: id.into(),
        name: tool.into(),
        arguments,
        thought_signature: None,
    }
}

fn search(id: &str, query: &str) -> Content {
    call(id, "search_tools", json!({"query": query}))
}

fn through(id: &str, tool: &str, arguments: Value) -> Content {
    call(
        id,
        "call_tool",
        json!({"name": tool, "arguments": arguments}),
    )
}

fn lookup(args: Value) -> (String, Value) {
    ("lookup".into(), args)
}

/// The part of a request that a provider caches first.
fn front(request: &Context) -> String {
    json!([request.system_prompt, request.tools]).to_string()
}

#[tokio::test]
async fn a_search_changes_nothing_before_the_conversation() {
    let mut chat = Chat::new();
    let args = json!({"path": "a.rs", "line": 7});
    let mut requests = chat
        .turn(vec![
            vec![search("find", "lookup")],
            vec![through("one", "lookup", args.clone())],
        ])
        .await;
    // A later turn needs no search, and may use the name itself.
    requests.extend(
        chat.turn(vec![
            vec![through("two", "lookup", args.clone())],
            vec![call("three", "lookup", args.clone())],
            vec![search("again", "lookup")],
        ])
        .await,
    );
    let names: Vec<_> = requests[0].tools.iter().map(|tool| &tool.name).collect();
    assert_eq!(names, ["search_tools", "call_tool", "read"]);
    assert!(requests[0]
        .system_prompt
        .as_deref()
        .unwrap()
        .contains("call_tool"));
    for request in &requests {
        assert_eq!(front(request), front(&requests[0]));
    }
    for pair in requests.windows(2) {
        let sent = json!(pair[0].messages).to_string();
        let next = json!(pair[1].messages).to_string();
        assert!(next.starts_with(&sent[..sent.len() - 1]));
    }
    assert_eq!(chat.ran(), vec![lookup(args); 3]);

    let found = chat.found("find");
    assert_eq!(found["matches"][0]["name"], "lookup");
    assert_eq!(found["matches"][0]["description"], "About lookup");
    let parameters = chat.tools[1].parameters();
    assert_eq!(found["matches"][0]["parameters"], parameters);
    let again = chat.found("again");
    assert_eq!(again["matches"][0]["already_loaded"], true);
    assert!(again["matches"][0].get("parameters").is_none());
}

#[tokio::test]
async fn all_but_the_saved_row_see_the_tool_that_runs() {
    let mut chat = Chat::new();
    let args = json!({"path": "a.rs"});
    chat.turn(vec![
        vec![search("find", "lookup")],
        vec![through("run", "lookup", args.clone())],
    ])
    .await;
    assert_eq!(*chat.asked.lock().unwrap(), [lookup(args.clone())]);
    let started = chat.events.iter().filter_map(|event| match event {
        AgentEvent::ToolExecutionStart {
            tool_name, args, ..
        } => Some((tool_name.clone(), args.clone())),
        _ => None,
    });
    assert_eq!(Vec::from_iter(started), [lookup(args)]);
    let ended = chat.events.iter().filter_map(|event| match event {
        AgentEvent::ToolExecutionEnd { tool_name, .. } => Some(tool_name.as_str()),
        _ => None,
    });
    assert_eq!(Vec::from_iter(ended), ["lookup"]);
    // Gemini pairs a result with its call by this name.
    assert_eq!(chat.row("run").tool_name, "call_tool");
    assert!(!chat.row("run").is_error);
}

#[tokio::test]
async fn a_denied_target_does_not_run() {
    let mut chat = Chat::new();
    chat.answer = PermissionDecision::Deny {
        reason: "no".into(),
    };
    chat.turn(vec![
        vec![search("find", "lookup")],
        vec![through("run", "lookup", json!({"path": "a"}))],
    ])
    .await;
    assert_eq!(chat.asked.lock().unwrap()[0].0, "lookup");
    assert!(chat.ran().is_empty());
    assert_eq!(chat.error("run"), "permission denied: no");
    assert_eq!(chat.row("run").tool_name, "call_tool");
    let denied = |event: &AgentEvent| matches!(event, AgentEvent::PermissionDenied { tool_name, .. } if tool_name == "lookup");
    assert!(chat.events.iter().any(denied));
}

#[tokio::test]
async fn a_tool_without_a_visible_definition_is_refused() {
    let mut chat = Chat::new();
    let args = json!({"path": "a"});
    chat.turn(vec![
        vec![
            search("find", "lookup"),
            // The model has not read the result of that search yet.
            through("beside", "lookup", args.clone()),
            through("guessed", "filler_1", args.clone()),
            call("direct", "filler_1", args.clone()),
            // Not among the tools of this turn at all.
            through("foreign", "deploy", args.clone()),
            // Listed, but Ocean's own.
            through("nested", "search_tools", json!({"query": "x"})),
            through("itself", "call_tool", json!({"name": "read"})),
        ],
        vec![through("listed", "read", args.clone())],
    ])
    .await;
    for id in ["beside", "guessed", "direct", "foreign"] {
        let error = chat.error(id);
        assert!(error.contains("call search_tools again"), "{error}");
    }
    for id in ["nested", "itself"] {
        assert!(chat.error(id).contains("call it directly"));
    }
    assert_eq!(chat.ran(), [("read".into(), args.clone())]);

    // The next turn no longer permits a tool that the last one found.
    chat.tools.remove(1);
    chat.tools.push(Fixture {
        name: "filler_8".into(),
        ..chat.tools[1].clone()
    });
    chat.turn(vec![vec![through("removed", "lookup", args)]])
        .await;
    assert!(chat.error("removed").contains("call search_tools again"));
    assert_eq!(chat.ran().len(), 1);
}

#[tokio::test]
async fn a_changed_definition_must_be_searched_again() {
    let mut chat = Chat::new();
    let args = json!({"path": "a"});
    chat.turn(vec![vec![search("find", "lookup")]]).await;
    chat.tools[1].description = "About lookup, version two".into();
    chat.turn(vec![
        vec![through("old", "lookup", args.clone())],
        vec![search("new", "lookup")],
        vec![through("run", "lookup", args.clone())],
    ])
    .await;
    assert!(chat.error("old").contains("definition changed"));
    let found = chat.found("new");
    assert_eq!(found["matches"][0]["already_loaded"], false);
    assert_eq!(
        found["matches"][0]["description"],
        "About lookup, version two"
    );
    assert_eq!(chat.ran(), [lookup(args)]);
}

#[tokio::test]
async fn arguments_are_read_and_checked_before_permission() {
    let mut chat = Chat::new();
    chat.turn(vec![
        vec![search("find", "lookup")],
        vec![
            through("missing", "lookup", json!({"line": 1})),
            through("list", "lookup", json!("[1]")),
            through("cut", "lookup", json!(r#"{"path": "a"#)),
            call(
                "flat",
                "call_tool",
                json!({"name": "lookup", "path": "a", "arguments": 1}),
            ),
        ],
    ])
    .await;
    assert!(chat.error("missing").contains("`lookup` is missing"));
    assert!(chat.error("missing").contains("`path`"));
    assert!(chat.error("list").contains("not an object"));
    assert!(chat.error("cut").contains("truncated"));
    assert!(chat.error("flat").contains(r#""arguments":{"#));
    assert!(chat.asked.lock().unwrap().is_empty() && chat.ran().is_empty());

    let text = json!(r#"{"path": "a", "line": 7}"#);
    chat.turn(vec![vec![through("text", "lookup", text)]]).await;
    assert_eq!(chat.ran(), [lookup(json!({"path": "a", "line": 7}))]);
}

#[tokio::test]
async fn the_last_round_runs_nothing_and_a_late_search_says_so() {
    let mut chat = Chat::new();
    let args = json!({"path": "a"});
    chat.turn(vec![vec![search("find", "lookup")]]).await;
    chat.max_turns = 3;
    chat.turn(vec![
        vec![through("runs", "lookup", args.clone())],
        vec![search("late", "filler")],
        vec![through("last", "lookup", args)],
    ])
    .await;
    assert!(chat.error("late").contains("another tool-use round"));
    assert!(chat.error("last").contains("budget"));
    assert_eq!(chat.row("last").tool_name, "call_tool");
    assert_eq!(chat.ran().len(), 1);
}

/// In a window that a few results fill, a tool that was found stays callable for the
/// rest of the turn.
#[tokio::test]
async fn a_small_window_keeps_what_a_search_found() {
    for (window, output) in [(8_192, 8_000), (12_288, 16_000), (16_384, 16_000)] {
        let mut chat = Chat::new();
        let url = "http://127.0.0.1:11434/v1";
        chat.model = Model::openai_compat("ollama", "m", url, window, 2_048);
        for tool in &mut chat.tools {
            tool.description = format!("About {}. {}", tool.name, "d".repeat(700));
            tool.output = output;
        }
        let args = json!({"path": "a"});
        let mut replies = vec![vec![search("find", "lookup about")]];
        replies.extend(["one", "two", "three"].map(|id| vec![call(id, "lookup", args.clone())]));
        chat.turn(replies).await;
        assert_eq!(chat.ran(), vec![lookup(args); 3], "{window}");
    }
}

/// A chat that comes from another model is full of `call_tool`.
#[tokio::test]
async fn a_route_without_call_tool_says_to_call_the_tool_itself() {
    let url = "http://127.0.0.1:11434/v1";
    let small = Model::openai_compat("ollama", "m", url, 32_768, 2_048);
    for model in [Model::codex("gpt-6.2", 272_000, 128_000), small] {
        let mut chat = Chat::new();
        chat.model = model;
        let args = json!({"path": "a"});
        chat.turn(vec![
            vec![through("copied", "lookup", args.clone())],
            vec![search("find", "lookup")],
            vec![through("again", "lookup", args.clone())],
            vec![call("run", "lookup", args.clone())],
        ])
        .await;
        for id in ["copied", "again"] {
            assert!(chat.error(id).contains("by its own name"));
        }
        assert_eq!(chat.ran(), [lookup(args)]);
    }
}

#[tokio::test]
async fn gemini_writes_the_arguments_as_text() {
    let argument_type = |request: &Context| {
        request.tools[1].parameters["properties"]["arguments"]["type"].to_string()
    };
    let mut chat = Chat::new();
    let requests = chat.turn(vec![]).await;
    assert_eq!(argument_type(&requests[0]), "\"object\"");

    let mut chat = Chat::new();
    chat.model = Model::gemini("gemini-4-pro", 1_000_000, 65_536);
    let requests = chat
        .turn(vec![
            vec![search("find", "lookup")],
            vec![through("run", "lookup", json!(r#"{"path":"a"}"#))],
        ])
        .await;
    assert_eq!(argument_type(&requests[0]), "\"string\"");
    assert_eq!(chat.ran(), [lookup(json!({"path": "a"}))]);
    assert_eq!(chat.row("run").tool_name, "call_tool");
}

#[tokio::test]
async fn a_real_tool_with_a_reserved_name_turns_search_off() {
    for name in ["call_tool", "search_tools"] {
        let mut chat = Chat::new();
        chat.tools[1].name = name.into();
        let args = json!({"path": "a"});
        let requests = chat.turn(vec![vec![call("own", name, args.clone())]]).await;
        assert_eq!(requests[0].tools.len(), chat.tools.len());
        assert_eq!(requests[0].system_prompt.as_deref(), Some("system"));
        assert_eq!(chat.ran(), [(name.into(), args)]);
    }
}
