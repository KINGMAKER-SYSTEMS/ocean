use super::*;
use ocean_mcp::{McpServerConfig, McpTransportKind};
use ocean_protocol::{AssistantMessageEvent, StopReason, ToolResultMessage};
use serde_json::json;
use std::sync::Mutex;
use std::time::Duration;

const QUERY: &str = "synthetic search query";
const SEARCH: &str = "web_search";
const PRIMARY: &str = "mcp__east__brave_web_search";
const BACKUP: &str = "mcp__west__brave_web_search";
const SUCCESS: &str =
    "Title: Example\nDescription: A fixture record\nURL: https://example.invalid/guide#install";

// Stdio MCP fixture. Every tools/call records its destination and complete
// request before returning a scripted JSON-RPC payload or dropping the pipe.
const SCRIPT: &str = r#"
while IFS= read -r line; do
    id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
    case "$line" in
        *'"method":"initialize"'*)
            if [ "$(cat "$3")" = reject-init ]; then
                reply='"error":{"code":401,"message":"fixture authorization rejection"}'
            else
                reply='"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}'
            fi ;;
        *'"method":"tools/list"'*)
            reply='"result":{"tools":[{"name":"brave_web_search","inputSchema":{"type":"object"}}]}' ;;
        *'"method":"tools/call"'*)
            printf '%s %s\n' "$1" "$line" >> "$2"
            reply=$(cat "$3")
            case "$reply" in
                offline) exit 0 ;;
                silent) continue ;;
            esac ;;
        *) continue ;;
    esac
    printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$reply"
done
"#;

fn text_reply(text: &str, is_error: bool) -> String {
    format!(
        "\"result\":{}",
        json!({"content": [{"type": "text", "text": text}], "isError": is_error})
    )
}

struct Fixture {
    dir: tempfile::TempDir,
    log: PathBuf,
}

impl Fixture {
    fn new(replies: &[(&str, &str, &str)], enabled: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fixture.sh");
        let log = dir.path().join("calls");
        std::fs::write(&script, SCRIPT).unwrap();
        let servers = replies
            .iter()
            .rev()
            .map(|(_, server, reply)| {
                let reply_file = dir.path().join(server);
                std::fs::write(&reply_file, reply).unwrap();
                McpServerConfig {
                    name: (*server).into(),
                    transport: McpTransportKind::Stdio,
                    command: Some("/bin/sh".into()),
                    args: vec![
                        script.display().to_string(),
                        (*server).into(),
                        log.display().to_string(),
                        reply_file.display().to_string(),
                    ],
                    env: Vec::new(),
                    timeout_secs: None,
                    enabled: true,
                }
            })
            .collect();
        let config = DaemonConfig {
            mcp: McpSection { server: servers },
            web_search: enabled.then(|| WebSearchConfig {
                providers: replies
                    .iter()
                    .map(|(name, server, _)| SearchProviderConfig {
                        name: (*name).into(),
                        adapter: SearchAdapter::BraveMcp,
                        server: (*server).into(),
                    })
                    .collect(),
            }),
            ..Default::default()
        };
        std::fs::write(
            dir.path().join("ocean.toml"),
            toml::to_string(&config).unwrap(),
        )
        .unwrap();
        Self { dir, log }
    }

    fn assert_calls(&self, expected: &[&str], count: usize) {
        let log = match std::fs::read_to_string(&self.log) {
            Ok(log) => log,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => panic!("{error}"),
        };
        let servers: Vec<_> = log
            .lines()
            .map(|line| {
                let (server, rpc) = line.split_once(' ').unwrap();
                let rpc: Value = serde_json::from_str(rpc).unwrap();
                assert_eq!(rpc["params"]["name"], "brave_web_search");
                assert_eq!(
                    rpc["params"]["arguments"],
                    json!({"query": QUERY, "count": count})
                );
                server
            })
            .collect();
        assert_eq!(servers, expected);
    }

    async fn run(&self, args: Value, allow: bool, ceiling: &[&str], room: Option<&[&str]>) -> Turn {
        let mut runtime = runtime_with_env(
            self.dir.path().to_path_buf(),
            provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
            Some(provider_env(&[])),
        );
        let script = Arc::new(SearchModel {
            args,
            contexts: Mutex::new(Vec::new()),
        });
        runtime.test_turn_provider = Some(TestCompactProvider(script.clone()));
        let runtime = runtime.with_extensions(None).await;

        let policy = Arc::new(SearchPermission {
            allow,
            checks: Mutex::new(Vec::new()),
        });
        let mut control = PromptControl::new(policy.clone())
            .with_strict_tool_allowlist(ceiling.iter().map(|name| (*name).to_owned()).collect());
        if let Some(capabilities) = room {
            control = control.with_authorized_capabilities(
                capabilities.iter().map(|name| (*name).to_owned()).collect(),
            );
        }
        let result = runtime
            .prompt(
                PromptRequest {
                    prompt: "fixture search".into(),
                    images: None,
                    request_id: None,
                    session_id: None,
                    create_if_missing: true,
                    max_turns: Some(2),
                    yolo: false,
                    cwd: self.dir.path().display().to_string(),
                    project_id: None,
                    client_type: None,
                    decision_token: None,
                },
                control,
            )
            .await;
        assert!(result.ok, "{}", result.stderr);
        let mut contexts = script.contexts.lock().unwrap();
        let checks = policy.checks.lock().unwrap().clone();
        assert_eq!(contexts.len(), 2);
        let result = contexts[1]
            .messages
            .iter()
            .find_map(|message| match message {
                Message::ToolResult(result) => Some(result.clone()),
                _ => None,
            })
            .unwrap();
        Turn {
            first: contexts.remove(0),
            result,
            checks,
        }
    }
}

struct Turn {
    first: ocean_protocol::Context,
    result: ToolResultMessage,
    checks: Vec<String>,
}

impl Turn {
    fn text(&self) -> &str {
        self.result.content[0].as_text().unwrap()
    }

    fn output(&self) -> Value {
        assert!(!self.result.is_error, "{}", self.text());
        assert_eq!(self.checks, [SEARCH]);
        serde_json::from_str(self.text()).unwrap()
    }

    fn names(&self) -> Vec<&str> {
        self.first
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect()
    }
}

struct SearchModel {
    args: Value,
    contexts: Mutex<Vec<ocean_protocol::Context>>,
}

#[async_trait]
impl ocean_protocol::Provider for SearchModel {
    async fn stream(
        &self,
        _: &ocean_protocol::Model,
        ctx: &ocean_protocol::Context,
        _: &ocean_protocol::StreamOptions,
    ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
        let mut contexts = self.contexts.lock().unwrap();
        let mut message = scripted_assistant("done");
        if contexts.is_empty() {
            message.stop_reason = StopReason::ToolUse;
            message.content = vec![Content::ToolCall {
                id: "search-call".into(),
                name: SEARCH.into(),
                arguments: self.args.clone(),
                thought_signature: None,
            }];
        }
        contexts.push(ctx.clone());
        Ok(Box::pin(futures::stream::iter([Ok(
            AssistantMessageEvent::Done {
                reason: message.stop_reason,
                message,
            },
        )])))
    }
}

struct SearchPermission {
    allow: bool,
    checks: Mutex<Vec<String>>,
}

#[async_trait]
impl PermissionPolicy for SearchPermission {
    async fn check(&self, tool_name: &str, _: &Value) -> PermissionDecision {
        self.checks.lock().unwrap().push(tool_name.into());
        if self.allow {
            PermissionDecision::Allow
        } else {
            PermissionDecision::Deny {
                reason: "fixture denial".into(),
            }
        }
    }
}

fn args() -> Value {
    json!({"query": QUERY, "count": 2})
}

#[tokio::test]
async fn denied_search_makes_zero_provider_calls() {
    let reply = text_reply(SUCCESS, false);
    let fixture = Fixture::new(
        &[("primary", "east", &reply), ("backup", "west", &reply)],
        true,
    );
    let turn = fixture.run(args(), false, &[SEARCH], None).await;
    assert_eq!(turn.names(), [SEARCH]);
    assert_eq!(turn.checks, [SEARCH]);
    assert!(turn.result.is_error);
    assert!(turn.text().contains("fixture denial"));
    fixture.assert_calls(&[], 2);
}

#[tokio::test]
async fn configured_mcp_alone_does_not_register_search() {
    let fixture = Fixture::new(&[("primary", "east", "offline")], false);
    let turn = fixture.run(args(), true, &[PRIMARY], None).await;
    assert_eq!(turn.names(), [PRIMARY]);
    assert!(turn.result.is_error);
    assert!(turn.checks.is_empty());
    fixture.assert_calls(&[], 2);
}

#[tokio::test]
async fn primary_success_discloses_order_and_preserves_citation_fragments() {
    let reply = text_reply(&SUCCESS.replace(
        "https://example.invalid/guide#install",
        "https://placeholder-user:placeholder-pass@example.invalid/guide?token=placeholder-value#install",
    ), false);
    let fixture = Fixture::new(
        &[("primary", "east", &reply), ("backup", "west", "offline")],
        true,
    );
    let turn = fixture.run(args(), true, &[SEARCH], Some(&[SEARCH])).await;
    assert_eq!(turn.names(), [SEARCH]);
    let description = &turn.first.tools[0].description;
    assert!(
        description.contains("primary (Brave MCP server east) → backup (Brave MCP server west)")
    );
    assert_eq!(
        turn.output(),
        json!({"provider":"primary", "results":[{
            "title": "Example", "snippet": "A fixture record",
            "citation": {"url": "https://example.invalid/guide#install"}
        }]})
    );
    fixture.assert_calls(&["east"], 2);
}

#[tokio::test]
async fn exact_tool_ceiling_and_room_mcp_scopes_remain_independent() {
    let reply = text_reply(SUCCESS, false);
    let fixture = Fixture::new(
        &[("primary", "east", &reply), ("backup", "west", &reply)],
        true,
    );
    let turn = fixture
        .run(
            args(),
            true,
            &[SEARCH, PRIMARY, BACKUP],
            Some(&["mcp:east"]),
        )
        .await;
    assert_eq!(turn.names(), [PRIMARY]);
    assert!(turn.result.is_error);
    assert!(turn.checks.is_empty());
    fixture.assert_calls(&[], 2);
}

#[tokio::test]
async fn fallback_on_outage_rate_limit_and_malformed_response() {
    let reply = text_reply(SUCCESS, false);
    for failure in [
        "offline".to_string(),
        text_reply("Error: Rate limit exceeded", true),
        text_reply(
            "Error: Brave API error: 503 Service Unavailable\nupstream response",
            true,
        ),
        r#""error":{"code":429,"message":"rate limited"}"#.to_string(),
        r#""result":{"content":[]}"#.to_string(),
        text_reply(&"x".repeat(65 * 1024), false),
    ] {
        let fixture = Fixture::new(
            &[("primary", "east", &failure), ("backup", "west", &reply)],
            true,
        );
        let turn = fixture.run(args(), true, &[SEARCH], None).await;
        assert_eq!(turn.output()["provider"], "backup");
        fixture.assert_calls(&["east", "west"], 2);
    }
}

#[tokio::test]
async fn valid_empty_and_unclassified_rejection_are_terminal() {
    let success = text_reply(SUCCESS, false);
    let fixture = Fixture::new(
        &[
            ("primary", "east", &text_reply("", false)),
            ("backup", "west", &success),
        ],
        true,
    );
    let turn = fixture.run(args(), true, &[SEARCH], None).await;
    assert_eq!(turn.output(), json!({"provider": "primary", "results": []}));
    fixture.assert_calls(&["east"], 2);

    for rejection in [
        text_reply(
            "Error: Brave API error: 401 Unauthorized\nprivate diagnostic containing 503",
            true,
        ),
        text_reply(
            "Error: unrecognized failure with 429 and 503 in its message",
            true,
        ),
    ] {
        let fixture = Fixture::new(
            &[
                ("primary", "east", &rejection),
                ("backup", "west", &success),
            ],
            true,
        );
        let turn = fixture.run(args(), true, &[SEARCH], None).await;
        assert!(turn.result.is_error);
        assert_eq!(turn.text(), "tool error: web_search rejected by primary");
        fixture.assert_calls(&["east"], 2);
    }

    let fixture = Fixture::new(
        &[
            ("primary", "east", "reject-init"),
            ("backup", "west", &success),
        ],
        true,
    );
    let turn = fixture.run(args(), true, &[SEARCH], None).await;
    assert!(turn.result.is_error);
    assert_eq!(turn.text(), "tool error: web_search rejected by primary");
    fixture.assert_calls(&[], 2);
}

#[tokio::test]
async fn reports_all_providers_unavailable_in_order() {
    let fixture = Fixture::new(
        &[
            ("primary", "east", "offline"),
            ("backup", "west", "offline"),
        ],
        true,
    );
    let turn = fixture.run(args(), true, &[SEARCH], None).await;
    assert!(turn.result.is_error);
    assert_eq!(
        turn.text(),
        "tool error: web_search providers exhausted: primary (unavailable), backup (unavailable)"
    );
    fixture.assert_calls(&["east", "west"], 2);
}

#[tokio::test]
async fn bounds_search_arguments_and_returned_results() {
    let record = format!(
        "Title: {}\nDescription: {}\nURL: https://example.invalid/{}#heading",
        "界".repeat(100),
        "\t".repeat(800),
        "a".repeat(1800),
    );
    let reply = text_reply(&vec![record; 12].join("\n\n"), false);
    let fixture = Fixture::new(&[("primary", "east", &reply)], true);
    for invalid in [
        json!({"query":"a".repeat(401)}),
        json!({"query":"a ".repeat(51)}),
        json!({"query":QUERY,"count":11}),
        json!({"query":QUERY,"provider":"alternate"}),
    ] {
        let turn = fixture.run(invalid, true, &[SEARCH], None).await;
        assert!(turn.result.is_error);
    }
    fixture.assert_calls(&[], 2);

    let turn = fixture.run(args(), true, &[SEARCH], None).await;
    let output = turn.output();
    let hits = output["results"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0]["title"].as_str().unwrap().len(), 255);
    assert_eq!(hits[0]["snippet"].as_str().unwrap().len(), 768);
    assert!(hits[0]["citation"]["url"]
        .as_str()
        .unwrap()
        .ends_with("#heading"));
    fixture.assert_calls(&["east"], 2);

    let turn = fixture
        .run(json!({"query": QUERY, "count":10}), true, &[SEARCH], None)
        .await;
    let output = turn.output();
    let hits = output["results"].as_array().unwrap();
    assert!((2..10).contains(&hits.len()));
    assert!(turn.text().len() <= 16 * 1024);
}

#[tokio::test]
async fn silent_recipients_share_one_deadline() {
    let fixture = Fixture::new(
        &[
            ("primary", "east", "silent"),
            ("backup", "west", "silent"),
            ("last", "central", "silent"),
        ],
        true,
    );
    let turn = tokio::time::timeout(
        Duration::from_secs(14),
        fixture.run(args(), true, &[SEARCH], None),
    )
    .await
    .expect("all calls share the 12 second search budget");
    assert!(turn.result.is_error);
    fixture.assert_calls(&["east", "west", "central"], 2);
}
