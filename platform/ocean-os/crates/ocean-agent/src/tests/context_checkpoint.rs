use super::*;
use ocean_protocol::{AssistantMessageEvent, AssistantMessageEventStream, Context, StreamOptions};
use ocean_runtime::{types::RetryScope, PermissionDecision, SteeringInbox, SteeringMessage};
use serde_json::json;
use std::sync::Mutex;
use tokio::sync::Notify;

const REPORT: &str = "Observed the workspace and wrote mutation.txt exactly once.";
const STEER: &str = "Keep the written file and continue with the investigation.";

#[derive(Default)]
struct CheckpointProvider(Mutex<Vec<Context>>);

fn call(name: &str, arguments: serde_json::Value) -> Content {
    // Reuse provider IDs across rounds to exercise runtime-owned identity.
    Content::ToolCall {
        id: format!("call_{name}"),
        name: name.into(),
        arguments,
        thought_signature: None,
    }
}

#[async_trait]
impl ocean_protocol::Provider for CheckpointProvider {
    async fn stream(
        &self,
        _: &Model,
        ctx: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let mut requests = self.0.lock().unwrap();
        let index = requests.len();
        requests.push(ctx.clone());
        let checkpoint_id = || {
            requests[1]
                .messages
                .iter()
                .find_map(|message| match message {
                    Message::ToolResult(result)
                        if result.tool_name == "checkpoint" && !result.is_error =>
                    {
                        result.content[0].as_text()
                    }
                    _ => None,
                })
                .expect("provider received the checkpoint id")
        };
        let rewind = |report| {
            call(
                "rewind",
                json!({"checkpoint_id": checkpoint_id(), "report": report}),
            )
        };
        let calls = match index {
            0 => vec![call("checkpoint", json!({"goal": "Explore the workspace"}))],
            1 => vec![call(
                "rewind",
                json!({"checkpoint_id": uuid::Uuid::nil(), "report": "wrong identity"}),
            )],
            2 => vec![
                call(
                    "write",
                    json!({"path": "mutation.txt", "content": "durable mutation"}),
                ),
                call("ls", json!({"path": "."})),
            ],
            3 => vec![
                rewind("must reject mixed batch"),
                call("ls", json!({"path": "."})),
            ],
            4 => vec![rewind("permission denied report")],
            5 => vec![rewind(REPORT)],
            6 => {
                return Err(ocean_protocol::Error::ProviderError {
                    status: 503,
                    body: "fixture retry".into(),
                })
            }
            7 => Vec::new(),
            8 => vec![rewind("stale after resume")],
            9 => Vec::new(),
            _ => panic!("unexpected provider request {index}"),
        };
        let mut message = scripted_assistant("done");
        if !calls.is_empty() {
            message.content = calls;
            message.stop_reason = StopReason::ToolUse;
        }
        Ok(Box::pin(futures::stream::iter([Ok(
            AssistantMessageEvent::Done {
                reason: message.stop_reason,
                message,
            },
        )])))
    }
}

#[derive(Default)]
struct HeldWrite {
    waiting: Notify,
    release: Notify,
}

#[async_trait]
impl PermissionPolicy for HeldWrite {
    async fn check(&self, tool: &str, args: &serde_json::Value) -> PermissionDecision {
        if tool == "write" {
            self.waiting.notify_one();
            self.release.notified().await;
        }
        if tool == "rewind" && args["report"] == "permission denied report" {
            return PermissionDecision::Deny {
                reason: "operator refused".into(),
            };
        }
        PermissionDecision::Allow
    }
}

fn context_runtime(dir: &Path) -> AgentRuntime {
    let rt = runtime(
        dir.to_path_buf(),
        provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
    );
    rt.state.write().unwrap().model.context_window = 24_000;
    rt
}

#[tokio::test]
async fn checkpoint_rewind_keeps_durable_batches_permissions_steering_and_retry() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = context_runtime(dir.path());
    let provider = Arc::new(CheckpointProvider::default());
    rt.test_turn_provider = Some(TestCompactProvider(provider.clone()));
    let original = (0..205)
        .map(|i| Message::user_text(format!("earlier operator input {i}")))
        .chain(tool_round("old-read-a", 22))
        .chain(tool_round("old-read-b", 22))
        .collect::<Vec<_>>();
    let (id, _) = seeded_session(&rt, original.clone());
    let prompt = |text: &str| PromptRequest {
        prompt: text.into(),
        images: None,
        request_id: None,
        session_id: Some(id),
        create_if_missing: false,
        max_turns: Some(10),
        yolo: false,
        cwd: dir.path().display().to_string(),
        project_id: None,
        client_type: Some("tui".into()),
        decision_token: None,
    };
    let inbox = Arc::new(SteeringInbox::new());
    let permission = Arc::new(HeldWrite::default());
    let (tx, mut events) = mpsc::unbounded_channel();
    let control = PromptControl::new(permission.clone())
        .with_steering(inbox.clone())
        .with_event_sink(tx);
    let file = dir.path().join("mutation.txt");
    let (response, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(rt.prompt(prompt("explore"), control), async {
            permission.waiting.notified().await;
            assert!(!file.exists(), "write still awaits permission");
            inbox
                .push(SteeringMessage {
                    id: "steer-1".into(),
                    text: STEER.into(),
                })
                .unwrap();
            permission.release.notify_one();
        })
    })
    .await
    .expect("prompt and permission fixture completed");
    assert!(response.ok, "{}", response.stderr);

    let events = std::iter::from_fn(|| events.try_recv().ok()).collect::<Vec<_>>();
    assert_eq!(events.iter().filter(|event| matches!(event, AgentEvent::ToolExecutionStart { tool_name, .. } if tool_name == "write")).count(), 1);
    assert!(events.iter().any(|event| matches!(event, AgentEvent::PermissionDenied { tool_name, .. } if tool_name == "rewind")));
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::ProviderRetrying {
            scope: RetryScope::Round,
            ..
        }
    )));
    assert_eq!(
        events
            .iter()
            .filter(
                |event| matches!(event, AgentEvent::SteeringDelivered { id, .. } if id == "steer-1")
            )
            .count(),
        1
    );
    let saved = session::load_resumable(dir.path(), id).unwrap().unwrap();
    assert_eq!(
        serde_json::to_vec(&saved.messages[..original.len()]).unwrap(),
        serde_json::to_vec(&original).unwrap()
    );
    let raw = serde_json::to_vec(&saved.messages).unwrap();
    assert!(rt
        .session_detail(id)
        .unwrap()
        .tool_context
        .iter()
        .any(|tool| tool.tool_name == "write" && tool.kind == "result"));
    {
        let requests = provider.0.lock().unwrap();
        assert!(requests[0]
            .tools
            .iter()
            .any(|tool| tool.name == "checkpoint"));
        assert!(serde_json::to_string(&requests[0].messages)
            .unwrap()
            .contains(COMPACTION_MARKER));
        let results = |index: usize| serde_json::to_string(&requests[index].messages).unwrap();
        assert!(results(2).contains("ID does not match"));
        assert!(results(4).contains("only tool call"));
        assert!(results(5).contains("operator refused"));
        let rewound = results(6);
        assert!(rewound.contains(REPORT) && rewound.contains(STEER));
        assert!(
            matches!(requests[6].messages.last(), Some(Message::User { content, .. })
            if content[0].as_text().unwrap().contains(REPORT))
        );
        assert!(
            !rewound.contains("durable mutation") && !rewound.contains("toolCallId\":\"call_ls")
        );
        assert_eq!(
            rewound,
            results(7),
            "retry received the exact same projection"
        );
    }

    let compact = Arc::new(CapturingCompactProvider::default());
    rt.test_compact_provider = Some(TestCompactProvider(compact.clone()));
    let result = rt.compact_session(id).await.unwrap();
    assert!(result.ok && result.elided_messages > 0, "{}", result.stderr);
    let request = compact.request.lock().unwrap().take().unwrap().1;
    let summarized = serde_json::to_string(&request.messages).unwrap();
    assert!(request.tools.is_empty());
    assert!(summarized.contains(REPORT) && !summarized.contains("durable mutation"));
    let saved = session::load_resumable(dir.path(), id).unwrap().unwrap();
    assert_eq!(serde_json::to_vec(&saved.messages).unwrap(), raw);

    drop(rt);
    let mut resumed = context_runtime(dir.path());
    resumed.test_turn_provider = Some(TestCompactProvider(provider.clone()));
    let response = resumed
        .prompt(prompt("continue"), PromptControl::yolo(true))
        .await;
    assert!(response.ok, "{}", response.stderr);
    let requests = provider.0.lock().unwrap();
    let resumed = serde_json::to_string(&requests[8].messages).unwrap();
    assert!(resumed.contains("bounded summary") && !resumed.contains("durable mutation"));
    let after_stale = serde_json::to_string(&requests[9].messages).unwrap();
    assert!(after_stale.contains("stale checkpoint: no open checkpoint"));
    assert_eq!(std::fs::read_to_string(file).unwrap(), "durable mutation");
}

#[tokio::test]
async fn checkpoint_rewind_keeps_every_row_of_a_chat_without_a_mark() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = context_runtime(dir.path());
    let original: Vec<_> = (0..205).map(|_| Message::user_text("old input")).collect();
    let (id, _) = seeded_session(&rt, original.clone());
    rt.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
        calls: Default::default(),
        rounds: vec![vec![AssistantMessageEvent::Done {
            reason: StopReason::Stop,
            message: scripted_assistant("done"),
        }]],
    })));
    let response = rt
        .prompt(
            PromptRequest {
                prompt: "continue".into(),
                images: None,
                request_id: None,
                session_id: Some(id),
                create_if_missing: false,
                max_turns: Some(1),
                yolo: true,
                cwd: dir.path().display().to_string(),
                project_id: None,
                client_type: Some("acp-zed".into()),
                decision_token: None,
            },
            PromptControl::yolo(true),
        )
        .await;
    assert!(response.ok, "{}", response.stderr);
    let saved = session::load_resumable(dir.path(), id).unwrap().unwrap();
    assert!(saved.context_history.is_some());
    assert_eq!(saved.messages.len(), 207);
    assert_eq!(
        serde_json::to_vec(&saved.messages[..205]).unwrap(),
        serde_json::to_vec(&original).unwrap()
    );
}

#[test]
fn a_capability_limit_offers_checkpoint_tools_only_when_it_names_both() {
    let offered = |limit: &[&str]| {
        let limit = limit.iter().map(|name| (*name).to_owned()).collect();
        checkpoint_tools_allowed(&PromptControl::yolo(false).with_authorized_capabilities(limit))
    };
    assert!(checkpoint_tools_allowed(&PromptControl::yolo(false)));
    assert!(offered(&["checkpoint", "builtin:rewind"]));
    assert!(!offered(&["checkpoint"]));
    assert!(!offered(&[]));
}
