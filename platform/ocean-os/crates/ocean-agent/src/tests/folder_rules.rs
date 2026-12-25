use super::session_goal::{bytes, goal_runtime, Requests};
use super::*;
use ocean_protocol::{AssistantMessageEvent, AssistantMessageEventStream, Context, StreamOptions};
use serde_json::json;
use std::sync::Mutex;

/// Reads the same file in the first two rounds of each turn, then answers.
#[derive(Default)]
struct Reader(Mutex<Vec<Context>>);

#[async_trait]
impl ocean_protocol::Provider for Reader {
    async fn stream(
        &self,
        _: &Model,
        context: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let mut requests = self.0.lock().unwrap();
        requests.push(context.clone());
        let mut message = scripted_assistant("done");
        if !requests.len().is_multiple_of(3) {
            message.stop_reason = StopReason::ToolUse;
            message.content = vec![Content::ToolCall {
                id: format!("call-{}", requests.len()),
                name: "read".into(),
                arguments: json!({"path": "crates/x/src/store.rs"}),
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

/// The request after the first read holds the rule, as a new row at its end. No
/// later request holds it twice, also in a daemon that was started again, and
/// each one begins with the exact bytes of the one before it.
#[tokio::test]
async fn an_agent_at_the_root_is_told_the_rule_of_a_file_once() {
    let config = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let project = project.path().canonicalize().unwrap();
    std::fs::create_dir(project.join(".git")).unwrap();
    std::fs::create_dir_all(project.join("crates/x/src")).unwrap();
    std::fs::write(project.join("AGENTS.md"), "Root rules.").unwrap();
    let rule = "- store.rs keeps its rows sorted.";
    let rules = format!("{rule}\n- cache.rs forgets.\n");
    std::fs::write(project.join("crates/x/AGENTS.md"), rules).unwrap();
    std::fs::write(project.join("crates/x/src/store.rs"), "fn main() {}").unwrap();

    let reader = Arc::<Reader>::default();
    let chat = SessionId::new_v4();
    for (prompt, is_wake) in [("one", false), ("two", false), ("Job 1 has ended.", true)] {
        let mut runtime = goal_runtime(config.path(), &Arc::<Requests>::default());
        runtime.set_test_turn_provider(reader.clone());
        let mut request = prompt_req(prompt, Some(chat));
        request.cwd = project.display().to_string();
        request.client_type = Some("tui".into());
        let control = PromptControl::yolo(true).as_wake(is_wake);
        let answer = runtime.prompt(request, control).await;
        assert!(answer.ok, "{prompt}: {}", answer.stderr);
        let detail = runtime.session_detail(chat).unwrap();
        let shown = detail.transcript.iter().any(|row| row.text.contains(rule));
        assert!(!shown, "a person did not write it");
    }

    let requests = reader.0.lock().unwrap();
    let held: Vec<_> = requests
        .iter()
        .map(|request| bytes(&request.messages).matches(rule).count())
        .collect();
    assert_eq!(held, [0, 1, 1, 1, 1, 1, 1, 1, 1]);
    let Some(Message::User { content, .. }) = requests[1].messages.last() else {
        panic!("the note comes last")
    };
    assert_eq!(
        content[0].as_text(),
        Some(
            format!("[Ocean runtime: Rules of this project, from crates/x/AGENTS.md:\n> {rule}\n]")
                .as_str()
        )
    );
    for pair in requests.windows(2) {
        assert_eq!(pair[1].system_prompt, pair[0].system_prompt);
        let sent = &pair[0].messages;
        assert_eq!(bytes(&pair[1].messages[..sent.len()]), bytes(sent));
    }
}
