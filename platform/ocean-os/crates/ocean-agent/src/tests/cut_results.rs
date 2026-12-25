use super::*;
use ocean_protocol::{AssistantMessageEvent, StopReason};
use ocean_runtime::{AgentTool, AgentToolResult};
use serde_json::json;
use std::sync::Mutex;

/// Returns 100 KB on one line, as a tool server or plugin of the turn does.
struct Export(String);

#[async_trait]
impl AgentTool for Export {
    fn name(&self) -> &str {
        "export"
    }
    fn description(&self) -> &str {
        "fixture"
    }
    fn parameters(&self) -> serde_json::Value {
        json!({"type": "object"})
    }
    async fn execute(&self, _: &str, _: serde_json::Value) -> Result<AgentToolResult, String> {
        Ok(AgentToolResult::text(self.0.clone()))
    }
}

/// Calls `export`, then reads on where its result says, and keeps both results.
#[derive(Default)]
struct Reader(Mutex<Vec<String>>);

#[async_trait]
impl ocean_protocol::Provider for Reader {
    async fn stream(
        &self,
        _: &ocean_protocol::Model,
        ctx: &ocean_protocol::Context,
        _: &ocean_protocol::StreamOptions,
    ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
        let mut results = self.0.lock().unwrap();
        let call = match ctx.messages.last() {
            Some(Message::ToolResult(result)) => {
                results.push(result.content[0].as_text().unwrap().to_string());
                link(&results[results.len() - 1])
                    .map(|(path, at)| ("read", json!({"path": path, "byte_offset": at})))
            }
            _ => Some(("export", json!({}))),
        };
        let mut message = scripted_assistant("done");
        if let Some((name, arguments)) = call {
            message.stop_reason = StopReason::ToolUse;
            message.content = vec![Content::ToolCall {
                id: name.into(),
                name: name.into(),
                arguments,
                thought_signature: None,
            }];
        }
        let done = AssistantMessageEvent::Done {
            reason: message.stop_reason,
            message,
        };
        Ok(Box::pin(futures::stream::iter([Ok(done)])))
    }
}

/// The address and the offset that a cut result names.
fn link(result: &str) -> Option<(&str, usize)> {
    let (_, link) = result.rsplit_once("the full output is saved: read ")?;
    let (path, at) = link.strip_suffix(" …]")?.split_once(" with byte_offset=")?;
    Some((path, at.parse().unwrap()))
}

#[tokio::test]
async fn a_cut_result_of_a_late_tool_can_be_read_on_in_the_same_turn() {
    let config = temp_config_dir("cut-results");
    let mut runtime = runtime_with_env(
        config.clone(),
        provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
        Some(provider_env(&[])),
    );
    let rows: String = (0..12_000).map(|row| format!("[{row:07}]")).collect();
    for (tools, linked) in [(&["export", "read"][..], true), (&["export"][..], false)] {
        let model = Arc::new(Reader::default());
        runtime.test_turn_provider = Some(TestCompactProvider(model.clone()));
        let control = PromptControl::yolo(true)
            .with_artifact_spill(true)
            .with_strict_tool_allowlist(tools.iter().map(|name| name.to_string()).collect())
            .with_extra_tools(vec![Arc::new(Export(rows.clone()))]);
        let result = runtime.prompt(prompt_req("go", None), control).await;
        assert!(result.ok, "{}", result.stderr);

        let results = model.0.lock().unwrap();
        assert!(results[0].starts_with(&rows[..32_768]));
        assert_eq!(
            link(&results[0]).is_some(),
            linked,
            "{:?}",
            &results[0][32_768..]
        );
        if linked {
            let next = &rows[32_768..][..1_000];
            assert!(results[1].contains(next), "{:.200}", results[1]);
        } else {
            assert!(!results[0].contains("artifact://"));
            assert_eq!(results.len(), 1);
        }
    }
    std::fs::remove_dir_all(config).unwrap();
}
