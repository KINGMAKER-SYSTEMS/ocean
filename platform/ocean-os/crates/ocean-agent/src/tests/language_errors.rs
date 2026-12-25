//! A turn that has the tool `lsp` hears of the errors that its changes bring.

use super::session_goal::{goal_runtime, turn_in, Requests};
use super::*;
use ocean_lsp::{ServerDef, Servers};
use ocean_protocol::{AssistantMessageEvent, AssistantMessageEventStream, Context, StreamOptions};
use serde_json::{json, Value};
use std::sync::Mutex;

/// Answers the first request, which is `initialize`, and reports an error in `a.rs` once
/// that is opened.
const SERVER: &str = r#"
send() { printf 'Content-Length: %s\r\n\r\n%s' "${#1}" "$1"; }
read -r header; read -r empty
send '{"jsonrpc":"2.0","id":1,"result":{}}'
send '{"jsonrpc":"2.0","method":"experimental/serverStatus","params":{"quiescent":true}}'
while read -r line; do
  case $line in *didOpen*)
    range='{"start":{"line":0,"character":0},"end":{"line":0,"character":1}}'
    send '{"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{"uri":"file://'"$PWD"'/a.rs","diagnostics":[{"range":'"$range"',"message":"no such name"}]}}'
  esac
done
"#;
static STUB: ServerDef = ServerDef {
    name: "stub",
    command: "sh",
    args: &["-c", SERVER],
    root_markers: &[],
    extensions: &["rs"],
};

/// Writes `a.rs`, then answers.
#[derive(Default)]
struct Writer(Mutex<Vec<Context>>);

#[async_trait]
impl ocean_protocol::Provider for Writer {
    async fn stream(
        &self,
        _: &Model,
        context: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let mut requests = self.0.lock().unwrap();
        requests.push(context.clone());
        let mut message = scripted_assistant("done");
        if requests.len() == 1 {
            message.stop_reason = StopReason::ToolUse;
            message.content = vec![Content::ToolCall {
                id: "call".into(),
                name: "write".into(),
                arguments: json!({"path": "a.rs", "content": "x\n"}),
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

/// Only its name matters.
struct Lsp;

#[async_trait]
impl ocean_runtime::AgentTool for Lsp {
    fn name(&self) -> &str {
        "lsp"
    }
    fn description(&self) -> &str {
        "fixture"
    }
    fn parameters(&self) -> Value {
        json!({"type": "object"})
    }
    async fn execute(&self, _: &str, _: Value) -> Result<ocean_runtime::AgentToolResult, String> {
        unreachable!()
    }
}

struct WithLsp(bool);

#[async_trait]
impl CapabilityProvider for WithLsp {
    fn id(&self) -> &str {
        "fixture"
    }
    async fn tools(&self, _: &SessionContext) -> Vec<SharedTool> {
        self.0
            .then(|| Arc::new(Lsp) as SharedTool)
            .into_iter()
            .collect()
    }
}

#[tokio::test]
async fn a_turn_with_the_tool_is_told_the_errors_of_its_changes() {
    for has_tool in [true, false] {
        let config = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let project = project.path().canonicalize().unwrap();
        let server = Servers::shared().get_or_start(&STUB, &project).await;
        let server = server.unwrap();
        assert!(
            server
                .wait_quiescent(std::time::Duration::from_secs(20))
                .await
        );

        let writer = Arc::<Writer>::default();
        let mut runtime = goal_runtime(config.path(), &Arc::<Requests>::default());
        runtime.set_test_turn_provider(writer.clone());
        runtime.capabilities = Arc::new(CapabilityRegistry::new(vec![
            Arc::new(builtin_provider(config.path())),
            Arc::new(WithLsp(has_tool)),
        ]));
        turn_in(&runtime, SessionId::new_v4(), "go", "tui", &project).await;

        let last = writer.0.lock().unwrap()[1].messages.last().cloned();
        let note = match last {
            Some(Message::User { content, .. }) => content[0].as_text().unwrap().to_owned(),
            _ => String::new(),
        };
        let error = "- a.rs line 1, stub (perhaps older than your change): no such name]";
        assert_eq!(note.ends_with(error), has_tool, "{note}");
    }
}
