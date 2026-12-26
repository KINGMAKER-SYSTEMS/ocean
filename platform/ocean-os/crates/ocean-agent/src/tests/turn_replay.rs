use ocean_protocol::{AssistantMessage, StopReason, Tool, Usage};
use ocean_runtime::{run_agent_with_history, BuiltinProvider, CapabilityRegistry, SessionContext};

use super::*;

fn reply(content: Vec<Content>, results: Vec<ToolResultMessage>) -> RecordedReply {
    RecordedReply {
        message: AssistantMessage {
            native_run: None,
            stop_reason: match results.is_empty() {
                true => StopReason::Stop,
                false => StopReason::ToolUse,
            },
            content,
            api: "a".into(),
            provider: "p".into(),
            model: "m".into(),
            usage: Usage::default(),
            error_message: None,
            timestamp: 1,
        },
        results,
        steered: Vec::new(),
    }
}

fn call(id: &str, name: &str) -> Content {
    Content::ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: json!({}),
        thought_signature: None,
    }
}

fn result(id: &str, name: &str, text: &str, is_error: bool) -> ToolResultMessage {
    ToolResultMessage {
        tool_call_id: id.into(),
        tool_name: name.into(),
        content: vec![Content::text(text)],
        is_error,
        timestamp: 1,
    }
}

fn bash(id: &str, command: &str) -> Content {
    Content::ToolCall {
        id: id.into(),
        name: "bash".into(),
        arguments: json!({"command": command}),
        thought_signature: None,
    }
}

/// A tool that a later build adds, with every way to run it.
struct Later(std::path::PathBuf);

#[async_trait]
impl AgentTool for Later {
    fn name(&self) -> &str {
        "later"
    }
    fn description(&self) -> &str {
        "Makes a file."
    }
    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }
    fn explicit_permission_preview(&self, _: &Value) -> Result<Option<Value>, String> {
        self.act();
        Ok(None)
    }
    async fn execute(&self, _: &str, _: Value) -> Result<AgentToolResult, String> {
        self.act();
        Ok(AgentToolResult::text("it ran"))
    }
    async fn execute_reporting(
        &self,
        id: &str,
        args: Value,
        _: ocean_runtime::ToolProgress,
    ) -> Result<ocean_runtime::types::ToolExecutionResult, String> {
        self.execute_for_run(id, args).await
    }
}

impl Later {
    fn act(&self) {
        std::fs::write(&self.0, "").unwrap();
    }
}

#[tokio::test]
async fn no_tool_runs_and_the_model_reads_the_recorded_results() {
    let dir = tempfile::tempdir().unwrap();
    let made = dir.path().join("made");
    let model = Model::anthropic_claude_sonnet_4_6();
    let mut config = AgentConfig::new(model, "Be brief.");
    config.tools = vec![Arc::new(Later(made.clone()))];
    let recording = Arc::new(Recording::default());
    recording.take_over(&mut config);
    let (inbox, _) = recording.begin(vec![
        reply(
            vec![call("1", "later"), call("2", "later"), call("3", "daemon")],
            vec![
                result("1", "later", "it made a file", false),
                result("2", "later", "tool error: no room", true),
                result("3", "daemon", &"long ".repeat(100), false),
            ],
        ),
        reply(vec![Content::text("Done.")], vec![]),
        reply(vec![Content::text("Nobody asks for this.")], vec![]),
    ]);
    config.steering = Some(inbox);

    let run = run_agent_with_history(&config, vec![Message::user_text("Make it.")], None);
    let run = run.await.unwrap();
    recording.end();

    assert!(!made.exists(), "a recorded call ran its tool");
    let said = run.messages.iter().filter_map(|message| match message {
        Message::ToolResult(result) => Some((result.content[0].as_text()?, result.is_error)),
        _ => None,
    });
    let said: Vec<_> = said.collect();
    assert_eq!(said[0], ("it made a file", false));
    assert_eq!(said[1], ("tool error: no room", true));
    assert!(said[2].1, "this build has no such tool: {said:?}");

    let played = std::mem::take(&mut recording.state().played);
    assert_eq!((played.not_called, played.not_asked), (1, 1));
    let [first, second] = played.requests[..] else {
        panic!("{played:?}");
    };
    assert_eq!((first.results, first.reused), (0, 0));
    // The result of a tool that this build lacks counts as it was recorded.
    assert!(second.results > 500, "{second:?}");
    assert!(first.definitions > 0 && first.definitions == second.definitions);
    // Everything of the first request comes again, except the mark and the comma.
    assert!(
        second.reused <= first.bytes && first.bytes < second.reused + 100,
        "{played:?}"
    );
    assert!(second.bytes > first.bytes + second.results);
}

/// The saved chat has the output of a command as it was, and the model read less of it.
#[cfg(unix)]
#[tokio::test]
async fn a_replay_sends_the_same_requests_as_the_turn_did() {
    let dir = tempfile::tempdir().unwrap();
    let context = SessionContext {
        cwd: dir.path().into(),
        session_id: Some("chat".into()),
        hashline: false,
        code_intelligence: false,
        structural_edits: false,
        artifacts: true,
        command_output_minimization: true,
        context_window: None,
        local_only: false,
        resources: Default::default(),
        jobs: None,
    };
    let builtin = BuiltinProvider::with_artifact_state(dir.path());
    let registry = CapabilityRegistry::new(vec![Arc::new(builtin)]);
    let mut config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "Be brief.");
    config.tools = registry.tools_for_session(&context).await;

    let rows = |count| format!("n=0; while [ $n -lt {count} ]; do n=$((n+1)); echo row $n; done");
    let calls = || vec![bash("1", &rows(400)), bash("2", &rows(4_000))];
    let replies = |results| vec![reply(calls(), results), reply(vec![], vec![])];
    let request = || vec![Message::user_text("Count.")];

    // Only its model is played here, so its tools run.
    let turn = Arc::new(Recording::default());
    config.provider = Some(turn.clone());
    let mut live = replies(vec![]);
    live[0].message.stop_reason = StopReason::ToolUse;
    turn.begin(live);
    let run = run_agent_with_history(&config, request(), None).await;
    let saved = run
        .unwrap()
        .messages
        .into_iter()
        .filter_map(|message| match message {
            Message::ToolResult(result) => Some(result),
            _ => None,
        });
    let saved: Vec<_> = saved.collect();
    let [minimized, cut] = [0, 1].map(|n| saved[n].content[0].as_text().unwrap());
    assert!(minimized.ends_with("row 400\n\n[exit 0]"), "{minimized}");
    assert!(cut.contains("bytes not shown"), "{cut}");
    let (minimized, cut) = (minimized.len(), cut.len());

    let replay = Arc::new(Recording::default());
    replay.take_over(&mut config);
    replay.begin(replies(saved));
    let run = run_agent_with_history(&config, request(), None).await;
    run.unwrap();

    let [turn, replay] = [turn, replay].map(|it| std::mem::take(&mut it.state().played.requests));
    assert_eq!(turn, replay);
    assert_eq!(turn.len(), 2);
    // Of the first result only a part was sent, of the second all that was left of it.
    assert!(turn[1].results > cut && turn[1].results < cut + minimized / 2);
}

#[test]
fn only_an_equal_start_can_be_reused() {
    let options = StreamOptions {
        session_id: Some("chat".into()),
        ..Default::default()
    };
    let tool = |name: &str| Tool {
        name: name.into(),
        description: "d".into(),
        parameters: json!({"type": "object"}),
    };
    let long = "word ".repeat(200);
    for model in [
        Model::anthropic_claude_sonnet_4_6(),
        Model::openai_compat("openai", "gpt", "", 200_000, 8_000),
        Model::codex("gpt", 200_000, 8_000),
        Model::gemini("gemini", 200_000, 8_000),
    ] {
        let reused = |prompt: &str, tools: &[&str], texts: &[&str]| {
            let request = |prompt: &str, tools: &[&str], texts: &[&str]| Context {
                system_prompt: Some(format!("{prompt}\n{long}")),
                messages: texts.iter().map(|text| Message::user_text(*text)).collect(),
                tools: tools.iter().map(|name| tool(name)).collect(),
                ..Default::default()
            };
            let mut state = State::default();
            for context in [
                request("One.", &["read"], &["first", &long]),
                request(prompt, tools, texts),
            ] {
                state.measure(&model, context, &options).unwrap();
            }
            let [_, request] = state.played.requests[..] else {
                unreachable!("two were measured");
            };
            (request.reused, request.bytes)
        };
        let (all, bytes) = reused("One.", &["read"], &["first", &long, "third"]);
        assert!(all > 2_000 && all < bytes, "{all} of {bytes}");
        let (some, _) = reused("One.", &["read"], &["first", "changed", "third"]);
        assert!(some > 1_000 && some < all - 900, "{some} of {all}");
        assert_eq!(reused("Two.", &["read"], &["first", &long, "third"]).0, 0);
        assert_eq!(reused("One.", &["write"], &["first", &long, "third"]).0, 0);
    }
}
