use super::*;
use ocean_protocol::{
    AssistantMessageEvent, AssistantMessageEventStream, Context, StopReason, StreamOptions,
};
use ocean_runtime::undo::UndoStore;
use serde_json::json;

/// Writes one file into the project, then says that it is done.
struct Writer;

#[async_trait]
impl ocean_protocol::Provider for Writer {
    async fn stream(
        &self,
        model: &Model,
        context: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let (reason, content) = match context.messages.last() {
            Some(Message::ToolResult(_)) => (StopReason::Stop, Content::text("done")),
            _ => {
                let write = Content::ToolCall {
                    id: "call".into(),
                    name: "write".into(),
                    arguments: json!({"path": "new.txt", "content": "new\n"}),
                    thought_signature: None,
                };
                (StopReason::ToolUse, write)
            }
        };
        let message = ocean_protocol::AssistantMessage {
            content: vec![content],
            api: model.api.clone(),
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: Default::default(),
            stop_reason: reason,
            error_message: None,
            timestamp: 0,
        };
        let done = AssistantMessageEvent::Done { reason, message };
        Ok(Box::pin(futures::stream::iter([Ok(done)])))
    }
}

#[tokio::test]
async fn a_turn_is_recorded_unless_it_belongs_to_the_factory() {
    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().canonicalize().unwrap();
    let config = home.join("config");
    let store = UndoStore::open(&home.join("undo"), Some(&home), &config).unwrap();
    let google = provider_config(ProviderId::Google, "gemini-2.0-flash", true);
    let mut runtime = runtime_with_env(config, google, None).with_undo(Some(store.clone()));
    runtime.set_test_turn_provider(Arc::new(Writer));

    for (client, project, recorded) in [
        (Some("tui"), "one", true),
        (Some("api"), "two", true),
        (None, "three", true),
        (Some("factory"), "four", false),
        (Some("tui"), "factory/worktrees/owner/repo/five", false),
    ] {
        let project = home.join(project);
        std::fs::create_dir_all(&project).unwrap();
        let mut git = std::process::Command::new("git");
        let git = git.args(["init", "-q"]).current_dir(&project);
        assert!(git.env("HOME", &home).status().unwrap().success());

        let mut request = provider_refusal_prompt(&runtime);
        request.cwd = project.to_str().unwrap().into();
        request.client_type = client.map(str::to_string);
        request.request_id = Some(RequestId::new_v4());
        let (chat, turn) = (request.session_id.unwrap(), request.request_id.unwrap());
        let result = runtime.prompt(request, PromptControl::yolo(true)).await;
        assert!(result.ok, "{}", result.stderr);
        let written = std::fs::read_to_string(project.join("new.txt")).unwrap();
        assert_eq!(written, "new\n");

        store.settle().await;
        let calls = store.calls(chat).await.unwrap();
        let calls: Vec<_> = calls.iter().map(|c| (c.turn, &c.record)).collect();
        assert_eq!(calls.len(), usize::from(recorded), "{client:?}");
        for (of, record) in calls {
            assert_eq!(of, turn);
            assert_eq!((&record.tool[..], &record.call[..]), ("write", "call"));
            assert_eq!(record.folder, project);
        }
        assert_eq!(store.not_recorded(turn), None);
    }
}
