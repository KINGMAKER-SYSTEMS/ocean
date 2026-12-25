use super::*;
use ocean_protocol::{AssistantMessageEvent, StopReason};
use serde_json::json;
use std::sync::Mutex;
use std::time::Duration;

const RUN: &str = "mcp__alpha__run";

// Ends in the middle of a call. Cannot start while the file `$1` is there, and
// waits while the file `$2` is.
const SERVER: &str = r#"
[ -e "$1" ] && exit 1
while [ -e "$2" ]; do sleep 0.05; done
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
        self.try_turn(control).await.unwrap()
    }

    async fn try_turn(&self, control: PromptControl) -> Result<Vec<String>, String> {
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
        if !result.ok {
            return Err(result.stderr);
        }
        let rounds = self.model.0.lock().unwrap();
        let tools = rounds[round].tools.iter();
        Ok(tools
            .map(|tool| serde_json::to_string(tool).unwrap())
            .collect())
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
        let args = ["server.sh", "broken", "slow"].map(|file| dir.join(file));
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

/// An agent whose tool list names exactly `tools`.
fn agent(tools: &[&str]) -> PromptControl {
    let tools: Vec<_> = tools.iter().map(|tool| tool.to_string()).collect();
    allow()
        .with_agent_name("helper")
        .with_tool_allowlist(tools.clone())
        .with_strict_tool_allowlist(tools)
}

#[tokio::test]
async fn a_turn_whose_agent_names_a_tool_waits_until_its_server_has_started() {
    let chat = Chat::new(&[]).await;
    let slow = chat.dir.path().join("slow");
    std::fs::write(&slow, "").unwrap();
    configure(chat.dir.path(), &["alpha"]);
    // Longer than a turn waits for a server that nobody names.
    let start = async {
        tokio::time::sleep(Duration::from_secs(11)).await;
        std::fs::remove_file(&slow).unwrap();
    };
    let (tools, ()) = tokio::join!(chat.try_turn(agent(&[RUN])), start);
    assert!(offers(&tools.unwrap(), RUN));
}

#[tokio::test]
async fn a_named_tool_whose_server_never_came_up_is_missing_and_not_unknown() {
    let chat = Chat::new(&[]).await;
    std::fs::write(chat.dir.path().join("broken"), "").unwrap();
    configure(chat.dir.path(), &["alpha"]);
    let tools = chat.turn(agent(&["read", RUN])).await;
    assert!(offers(&tools, "read") && !offers(&tools, RUN));
    let rounds = std::mem::take(&mut *chat.model.0.lock().unwrap());
    let prompt = rounds[0].system_prompt.as_deref().unwrap();
    assert!(prompt.contains("have not connected yet: `mcp__alpha__run`"));

    let unknown = chat.try_turn(agent(&["read", "mcp__beta__run"])).await;
    assert!(unknown.unwrap_err().contains("unknown_agent_tools"));
}

#[tokio::test]
async fn a_changed_ocean_toml_counts_from_the_next_turn() {
    let chat = Chat::new(&[]).await;
    assert!(!offers(&chat.turn(allow()).await, RUN));

    configure(chat.dir.path(), &["alpha", "beta"]);
    let both = chat.turn(allow()).await;
    assert!(offers(&both, RUN) && offers(&both, "mcp__beta__look"));
    assert_eq!(chat.runtime.tool_servers().settings_problems, []);

    // Half written: nothing changes, and the owner can see why.
    let settings = chat.dir.path().join("ocean.toml");
    let text = std::fs::read_to_string(&settings).unwrap();
    std::fs::write(&settings, format!("{text}[[mcp.server]\n")).unwrap();
    assert_eq!(chat.turn(allow()).await, both);
    let report = chat.runtime.tool_servers();
    assert!(report.servers.iter().all(|server| server.state == "ready"));
    let [problem] = &report.settings_problems[..] else {
        panic!("{report:?}");
    };
    assert_eq!(
        (problem.section.as_str(), problem.line),
        ("ocean.toml", Some(9))
    );

    // One wrong entry: its server is down and keeps its tools.
    let wrong = text.replacen("command = '/bin/sh'", "command = 5", 1);
    std::fs::write(&settings, wrong).unwrap();
    assert_eq!(chat.turn(allow()).await, both);
    let report = chat.runtime.tool_servers();
    let states: Vec<_> = report.servers.iter().map(|server| &*server.state).collect();
    assert_eq!(states, ["down", "ready"]);
    assert_eq!(report.settings_problems, chat.runtime.settings_problems());
    assert_eq!(report.settings_problems[0].line, Some(3));

    configure(chat.dir.path(), &["beta"]);
    let one = chat.turn(allow()).await;
    assert!(!offers(&one, RUN) && offers(&one, "mcp__beta__run"));
    assert_eq!(chat.runtime.settings_problems(), []);
}

#[tokio::test]
async fn stop_ends_the_wait_for_a_starting_server() {
    let chat = Chat::new(&[]).await;
    std::fs::write(chat.dir.path().join("slow"), "").unwrap();
    configure(chat.dir.path(), &["alpha"]);
    let cancel = CancellationToken::new();
    let asked = std::time::Instant::now();
    let stop = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel.cancel();
    };
    let turn = chat.try_turn(allow().with_cancel(cancel.clone()));
    let _ = tokio::join!(turn, stop);
    assert!(
        asked.elapsed() < Duration::from_secs(8),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(chat.runtime.tool_servers().servers[0].state, "starting");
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
    let cancel = CancellationToken::new();
    runtime.prepare_tool_servers([None, None], &cancel).await;
    let context = SessionContext::default();
    let tools = runtime.capabilities.tools_for_session(&context).await;
    assert!(tools.iter().any(|tool| tool.name() == RUN));
}

#[tokio::test]
async fn a_search_recipient_stays_one_until_the_search_tool_changes_too() {
    let search = "[[web_search.providers]]\nname = 'p'\nadapter = 'brave_mcp'\nserver = 'alpha'\n";
    let chat = Chat::new(&["alpha"]).await;
    let settings = chat.dir.path().join("ocean.toml");
    let servers = std::fs::read_to_string(&settings).unwrap();
    std::fs::write(&settings, format!("{servers}{search}")).unwrap();
    let start = Settings::load(chat.dir.path());
    let configured = ConfiguredServers::start(chat.dir.path(), &start);
    configured.provider().wait_for_start().await;

    // Any other settings for the server would open a new connection.
    std::fs::write(&settings, servers).unwrap();
    configured.follow();
    assert_eq!(configured.provider().status()[0].state, "ready");
}

#[tokio::test]
async fn a_removed_server_stays_away_after_a_start_with_a_broken_ocean_toml() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("server.sh"), SERVER).unwrap();
    let state = dir.path().join("state");
    let start = || {
        let settings = Settings::load_and_keep(dir.path(), Some(&state));
        ConfiguredServers::start(dir.path(), &settings)
    };
    let names = |configured: &ConfiguredServers| {
        let servers = configured.provider().status().into_iter();
        servers.map(|server| server.name).collect::<Vec<_>>()
    };
    configure(dir.path(), &["alpha", "beta"]);
    let running = start();
    assert_eq!(names(&running), ["alpha", "beta"]);
    configure(dir.path(), &["beta"]);
    running.follow();
    assert_eq!(names(&running), ["beta"]);

    std::fs::write(dir.path().join("ocean.toml"), "[[mcp.server]\n").unwrap();
    running.follow();
    assert_eq!(names(&running), ["beta"]);
    let restarted = start();
    assert_eq!(names(&restarted), ["beta"]);

    // A daemon that started from the copy keeps it up to date as well.
    configure(dir.path(), &["alpha"]);
    restarted.follow();
    std::fs::write(dir.path().join("ocean.toml"), "[[mcp.server]\n").unwrap();
    assert_eq!(names(&start()), ["alpha"]);
}
