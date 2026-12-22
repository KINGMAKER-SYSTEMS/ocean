use super::*;
use ocean_core::{SessionGoalStatus, SessionGoalUpdate};
use ocean_protocol::{AssistantMessageEvent, AssistantMessageEventStream, Context, StreamOptions};
use std::sync::Mutex;

/// Records every request the runtime hands a provider.
#[derive(Default)]
struct Requests(Mutex<Vec<Context>>);

#[async_trait]
impl ocean_protocol::Provider for Requests {
    async fn stream(
        &self,
        _: &Model,
        ctx: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        self.0.lock().unwrap().push(ctx.clone());
        Ok(Box::pin(futures::stream::iter(vec![Ok(
            AssistantMessageEvent::Done {
                reason: StopReason::Stop,
                message: scripted_assistant("done"),
            },
        )])))
    }
}

fn goal_runtime(config_dir: &Path, requests: &Arc<Requests>) -> AgentRuntime {
    let mut rt = runtime_with_env(
        config_dir.to_path_buf(),
        provider_config(ProviderId::Fake, ocean_runtime::FAKE_TOOL_MODEL, false),
        Some(provider_env(&[])),
    );
    // Room for the whole history, so the window never trims what is compared.
    rt.state.write().unwrap().model.context_window = 200_000;
    rt.test_turn_provider = Some(TestCompactProvider(requests.clone()));
    rt
}

async fn turn(rt: &AgentRuntime, id: SessionId, prompt: &str, client: &str) {
    let mut req = prompt_req(prompt, Some(id));
    req.cwd = rt.config_dir.display().to_string();
    req.client_type = Some(client.into());
    let response = rt.prompt(req, PromptControl::yolo(true)).await;
    assert!(response.ok, "{prompt}: {}", response.stderr);
}

async fn update(rt: &AgentRuntime, id: SessionId, update: SessionGoalUpdate) -> bool {
    let lease = rt.session_operation(id).await;
    let (_, changed) = rt
        .update_session_goal_with_lease(&lease, update)
        .unwrap()
        .expect("session exists");
    changed
}

fn set(text: &str) -> SessionGoalUpdate {
    SessionGoalUpdate::Set { text: text.into() }
}

fn bytes<T: serde::Serialize>(value: &[T]) -> String {
    serde_json::to_string(value).unwrap()
}

fn latest_user_text(ctx: &Context) -> String {
    match ctx.messages.last() {
        Some(Message::User { content, .. }) => {
            content.iter().filter_map(Content::as_text).collect()
        }
        other => panic!("the request must end with the user's message: {other:?}"),
    }
}

/// Every turn sees the goal as it stands, and changing it costs no cached
/// prompt: the system prompt and tools stay the same bytes, and each request
/// starts with the exact messages of the one before it.
#[tokio::test]
async fn each_turn_carries_the_current_goal_and_keeps_the_cached_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(Requests::default());
    let rt = goal_runtime(dir.path(), &requests);
    let id = SessionId::new_v4();

    turn(&rt, id, "one", "tui").await;
    assert!(update(&rt, id, set("ship it")).await);
    turn(&rt, id, "two", "tui").await;
    turn(&rt, id, "three", "tui").await;
    assert!(update(&rt, id, set("write \"docs\"")).await);
    // A restarted daemon reads the goal back from disk.
    let rt = goal_runtime(dir.path(), &requests);
    turn(&rt, id, "four", "tui").await;
    assert!(update(&rt, id, SessionGoalUpdate::Complete).await);
    turn(&rt, id, "five", "tui").await;
    turn(&rt, id, "six", "tui").await;
    assert!(update(&rt, id, set("last")).await);
    turn(&rt, id, "seven", "tui").await;
    assert!(update(&rt, id, SessionGoalUpdate::Clear).await);
    turn(&rt, id, "eight", "tui").await;
    turn(&rt, id, "nine", "tui").await;

    let requests = requests.0.lock().unwrap();
    let texts: Vec<String> = requests.iter().map(latest_user_text).collect();
    assert_eq!(texts.len(), 9);
    for (text, prompt, goal) in [
        (&texts[1], "two", r#"Goal: "ship it""#),
        (&texts[2], "three", r#"Goal: "ship it""#),
        (&texts[3], "four", r#"Goal: "write \"docs\"""#),
        (&texts[6], "seven", r#"Goal: "last""#),
    ] {
        assert!(text.starts_with("[TUI] [session goal]\n"), "{text}");
        assert!(text.contains(&format!("\n{goal}\n[end session goal]\n\n")));
        assert!(text.ends_with(&format!("\n\n{prompt}")), "{text}");
    }
    // The turn after a goal ends retracts it once, then nothing is added.
    assert!(
        texts[4].contains("ended the earlier session goal (done)") && !texts[4].contains("Goal:")
    );
    assert!(texts[7].contains("removed") && !texts[7].contains("Goal:"));
    assert_eq!(texts[0], "[TUI] one");
    assert_eq!(texts[5], "[TUI] six");
    assert_eq!(texts[8], "[TUI] nine");

    for pair in requests.windows(2) {
        assert_eq!(pair[0].system_prompt, pair[1].system_prompt);
        assert!(!pair[0].tools.is_empty());
        assert_eq!(bytes(&pair[0].tools), bytes(&pair[1].tools));
        assert_eq!(
            bytes(&pair[0].messages),
            bytes(&pair[1].messages[..pair[0].messages.len()]),
            "earlier messages must not be rewritten"
        );
    }
    assert!(!requests[1]
        .system_prompt
        .as_deref()
        .unwrap()
        .contains("ship it"));

    // People see their own words, not the block.
    let shown: Vec<String> = rt
        .session_detail(id)
        .unwrap()
        .transcript
        .into_iter()
        .filter(|entry| entry.role == "user")
        .map(|entry| entry.text)
        .collect();
    assert_eq!(
        shown,
        ["one", "two", "three", "four", "five", "six", "seven", "eight", "nine"]
    );
}

#[tokio::test]
async fn goal_updates_persist_without_moving_the_model_pin() {
    let dir = tempfile::tempdir().unwrap();
    let rt = goal_runtime(dir.path(), &Arc::default());
    let (id, _, _) = rt
        .create_session(dir.path().to_str().unwrap(), Some("tui".into()))
        .unwrap();
    let config = |rt: &AgentRuntime| rt.session_model_config_optional(id).unwrap().unwrap();
    let before = config(&rt);
    assert_eq!(before.goal, None);

    assert!(update(&rt, id, set("  ship it\n")).await);
    let after = config(&goal_runtime(dir.path(), &Arc::default()));
    let goal = after.goal.clone().unwrap();
    assert_eq!(goal.text, "ship it");
    assert_eq!(goal.status, SessionGoalStatus::Active);
    assert_eq!(
        SessionModelConfig {
            goal: None,
            ..after
        },
        before,
        "nothing but the goal may change"
    );
    // Repeating the goal writes nothing.
    assert!(!update(&rt, id, set("ship it")).await);
    assert_eq!(config(&rt).goal, Some(goal));

    let lease = rt.session_operation(id).await;
    for (text, refused) in [
        (String::from(" \n"), SessionGoalError::Empty),
        (
            "x".repeat(SESSION_GOAL_MAX_BYTES + 1),
            SessionGoalError::TooLong,
        ),
    ] {
        let error = rt
            .update_session_goal_with_lease(&lease, SessionGoalUpdate::Set { text })
            .unwrap_err();
        assert_eq!(error.downcast_ref(), Some(&refused));
    }
    assert_eq!(config(&rt).goal.unwrap().text, "ship it");
    drop(lease);

    let missing = rt.session_operation(SessionId::new_v4()).await;
    assert!(rt
        .update_session_goal_with_lease(&missing, SessionGoalUpdate::Clear)
        .unwrap()
        .is_none());
}

/// Compaction folds the goal's own messages into a summary. The goal stays, and
/// one cleared afterwards is still retracted.
#[tokio::test]
async fn goal_survives_compaction() {
    let (rt, _) = compact_runtime(
        "goal-compact",
        vec![
            AssistantMessageEvent::TextDelta {
                content_index: 0,
                delta: "summary".into(),
            },
            AssistantMessageEvent::Done {
                reason: StopReason::Stop,
                message: scripted_assistant(""),
            },
        ],
    );
    let (id, _) = seeded_session(&rt, (0..6).map(|_| big_user(200)).collect());
    assert!(update(&rt, id, set("ship it")).await);
    let mut stored = session::load(&rt.config_dir, id).unwrap();
    assert!(stored.next_goal_block().contains("ship it"));
    session::save(&rt.config_dir, &stored).unwrap();

    let compacted = rt.compact_session(id).await.unwrap();
    assert!(compacted.ok && compacted.elided_messages > 0);
    let mut stored = session::load(&rt.config_dir, id).unwrap();
    assert!(stored.next_goal_block().contains("ship it"));
    assert_eq!(stored.update_goal(SessionGoalUpdate::Clear), Ok(true));
    assert!(stored.next_goal_block().contains("removed"));
    assert_eq!(stored.next_goal_block(), "");
    let _ = std::fs::remove_dir_all(&rt.config_dir);
}

/// Several people post into a Room session, so nobody may set a goal there and
/// no goal steers a Room turn, not even one set before the Room used it.
#[tokio::test]
async fn room_sessions_have_no_goal() {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(Requests::default());
    let rt = goal_runtime(dir.path(), &requests);
    let id = SessionId::new_v4();
    turn(&rt, id, "one", "tui").await;
    assert!(update(&rt, id, set("ship it")).await);
    turn(&rt, id, "two", "room").await;
    assert_eq!(
        requests
            .0
            .lock()
            .unwrap()
            .last()
            .map(latest_user_text)
            .unwrap()
            .lines()
            .last(),
        Some("[?] two")
    );

    let lease = rt.session_operation(id).await;
    let error = rt
        .update_session_goal_with_lease(&lease, set("mine now"))
        .unwrap_err();
    assert_eq!(error.downcast_ref(), Some(&SessionGoalError::RoomSession));
}
