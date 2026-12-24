use super::*;
use ocean_protocol::{AssistantMessageEvent, StopReason};
use serde_json::json;
use std::sync::Mutex;
use std::time::Duration;

const RUN: &str = "mcp__alpha__run";

// Ends in the middle of a call, and cannot start while the file `$1` is there.
const SERVER: &str = r#"
[ -e "$1" ] && exit 1
while IFS= read -r line; do
    id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
    case "$line" in
        *'"method":"initialize"'*) result='{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}' ;;
        *'"method":"tools/list"'*) result='{"tools":[{"name":"run"},{"name":"look"}]}' ;;
        *'"method":"tools/call"'*) exit 1 ;;
        *) continue ;;
    esac
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;

/// Calls `run` once, in its first round, and keeps what every round offered.
#[derive(Default)]
struct Model(Mutex<Vec<ocean_protocol::Context>>);

#[async_trait]
impl ocean_protocol::Provider for Model {
    async fn stream(
        &self,
        _: &ocean_protocol::Model,
        ctx: &ocean_protocol::Context,
        _: &ocean_protocol::StreamOptions,
    ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
        let mut rounds = self.0.lock().unwrap();
        let mut message = scripted_assistant("done");
        if rounds.is_empty() {
            message.stop_reason = StopReason::ToolUse;
            message.content = vec![Content::ToolCall {
                id: "call".into(),
                name: RUN.into(),
                arguments: json!({}),
                thought_signature: None,
            }];
        }
        rounds.push(ctx.clone());
        let done = AssistantMessageEvent::Done {
            reason: message.stop_reason,
            message,
        };
        Ok(Box::pin(futures::stream::iter([Ok(done)])))
    }
}

struct Chat {
    dir: tempfile::TempDir,
    runtime: AgentRuntime,
    model: Arc<Model>,
    session: SessionId,
}

impl Chat {
    async fn new(servers: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("server.sh"), SERVER).unwrap();
        configure(dir.path(), servers);
        let mut runtime = runtime_with_env(
            dir.path().to_path_buf(),
            provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
            Some(provider_env(&[])),
        );
        let model = Arc::new(Model::default());
        runtime.test_turn_provider = Some(TestCompactProvider(model.clone()));
        Self {
            runtime: runtime.with_extensions(None).await,
            dir,
            model,
            session: SessionId::new_v4(),
        }
    }

    /// One turn. Returns every tool its first request offered, as sent.
    async fn turn(&self, control: PromptControl) -> Vec<String> {
        let round = self.model.0.lock().unwrap().len();
        let request = PromptRequest {
            prompt: "go".into(),
            images: None,
            request_id: None,
            session_id: Some(self.session),
            create_if_missing: true,
            max_turns: None,
            yolo: false,
            cwd: self.dir.path().display().to_string(),
            project_id: None,
            client_type: None,
            decision_token: None,
        };
        let result = self.runtime.prompt(request, control).await;
        assert!(result.ok, "{}", result.stderr);
        let rounds = self.model.0.lock().unwrap();
        let tools = rounds[round].tools.iter();
        tools
            .map(|tool| serde_json::to_string(tool).unwrap())
            .collect()
    }

    async fn wait_for_state(&self, state: &str) {
        tokio::time::timeout(Duration::from_secs(20), async {
            while self.runtime.tool_servers().servers[0].state != state {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("never {state}"));
    }
}

fn allow() -> PromptControl {
    PromptControl::new(Arc::new(ocean_runtime::AllowAllPolicy))
}

fn configure(dir: &Path, servers: &[&str]) {
    let entries = servers.iter().map(|name| {
        let args = ["server.sh", "broken"].map(|file| dir.join(file));
        format!("[[mcp.server]]\nname = '{name}'\ncommand = '/bin/sh'\nargs = {args:?}\n")
    });
    std::fs::write(dir.join("ocean.toml"), entries.collect::<String>()).unwrap();
}

fn offers(tools: &[String], name: &str) -> bool {
    let name = format!("\"{name}\"");
    tools.iter().any(|tool| tool.contains(&name))
}

#[tokio::test]
async fn a_server_that_goes_down_leaves_the_tools_of_a_running_chat_as_they_were() {
    let chat = Chat::new(&["alpha"]).await;
    let broken = chat.dir.path().join("broken");
    // The server starts by now or soon, and the first turn waits for it.
    chat.wait_for_state("ready").await;
    std::fs::write(&broken, "").unwrap();
    let first = chat.turn(allow()).await;
    assert!(offers(&first, RUN));

    chat.wait_for_state("down").await;
    assert_eq!(chat.turn(allow()).await, first);

    std::fs::remove_file(&broken).unwrap();
    chat.wait_for_state("ready").await;
    assert_eq!(chat.turn(allow()).await, first);
}

#[tokio::test]
async fn the_first_turn_waits_for_a_starting_server_unless_it_may_use_no_tools() {
    let chat = Chat::new(&["alpha"]).await;
    let none = chat.turn(allow().without_tools()).await;
    assert!(none.is_empty(), "{none:?}");
    assert!(offers(&chat.turn(allow()).await, RUN));
}

#[tokio::test]
async fn a_changed_ocean_toml_counts_from_the_next_turn() {
    let chat = Chat::new(&[]).await;
    assert!(!offers(&chat.turn(allow()).await, RUN));

    configure(chat.dir.path(), &["alpha", "beta"]);
    let both = chat.turn(allow()).await;
    assert!(offers(&both, RUN) && offers(&both, "mcp__beta__look"));
    assert!(chat.runtime.tool_servers().settings_error.is_none());

    // Half written: nothing changes, and the owner can see why.
    std::fs::write(chat.dir.path().join("ocean.toml"), "[[mcp.server]\n").unwrap();
    assert_eq!(chat.turn(allow()).await, both);
    let report = chat.runtime.tool_servers();
    assert_eq!(report.servers.len(), 2);
    assert!(report.settings_error.is_some());

    configure(chat.dir.path(), &["beta"]);
    let one = chat.turn(allow()).await;
    assert!(!offers(&one, RUN) && offers(&one, "mcp__beta__run"));
}

#[tokio::test]
async fn tool_servers_join_in_when_a_broken_ocean_toml_is_corrected() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("ocean.toml"), "[[mcp.server]\n").unwrap();
    std::fs::write(dir.path().join("server.sh"), SERVER).unwrap();
    let runtime = runtime_with_env(
        dir.path().to_path_buf(),
        provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
        Some(provider_env(&[])),
    );
    let runtime = runtime.with_extensions(None).await;
    assert!(runtime.tool_servers().servers.is_empty());
    configure(dir.path(), &["alpha"]);
    runtime.follow_tool_server_settings();
    let context = SessionContext::default();
    let tools = runtime.capabilities.tools_for_session(&context).await;
    assert!(tools.iter().any(|tool| tool.name() == RUN));
}
