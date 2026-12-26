use super::*;
use ocean_protocol::{
    AssistantMessageEvent, AssistantMessageEventStream, Context, StopReason, StreamOptions,
};
use ocean_spawn::walls::{Mode, Network, Wall};
use serde_json::json;

/// Runs one command, then says that it is done.
struct Runs(String);

#[async_trait]
impl ocean_protocol::Provider for Runs {
    async fn stream(
        &self,
        model: &Model,
        context: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let (reason, content) = match context.messages.last() {
            Some(Message::ToolResult(_)) => (StopReason::Stop, Content::text("done")),
            _ => {
                let run = Content::ToolCall {
                    id: "call".into(),
                    name: "bash".into(),
                    arguments: json!({ "command": self.0 }),
                    thought_signature: None,
                };
                (StopReason::ToolUse, run)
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
            native_run: None,
            timestamp: 0,
        };
        let done = AssistantMessageEvent::Done { reason, message };
        Ok(Box::pin(futures::stream::iter([Ok(done)])))
    }
}

#[tokio::test]
async fn only_the_commands_of_the_factory_have_a_wall() {
    let on_github = std::env::var_os("GITHUB_ACTIONS").is_some();
    if cfg!(target_os = "linux") && !on_github && !Path::new("/usr/bin/bwrap").exists() {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let home = folder.path().canonicalize().unwrap();
    let project = home.join("project");
    std::fs::create_dir(&project).unwrap();
    let wall = Wall {
        mode: Mode::Block,
        home: home.clone(),
        project: PathBuf::new(),
        writable: Vec::new(),
        logins: Vec::new(),
        private: Vec::new(),
        network: Network::Open,
        closed_ports: Vec::new(),
        tag: "test".into(),
    };
    let google = provider_config(ProviderId::Google, "gemini-2.0-flash", true);
    let runtime = runtime_with_env(home.join("config"), google, None);
    let mut runtime = runtime.with_factory_wall(Some(wall));
    runtime.set_test_turn_provider(Arc::new(Runs("touch inside; touch ../outside".into())));

    for (client, has_wall) in [("tui", false), ("factory", true)] {
        let mut request = provider_refusal_prompt(&runtime);
        request.cwd = project.to_str().unwrap().into();
        request.client_type = Some(client.into());
        request.request_id = Some(RequestId::new_v4());
        let result = runtime.prompt(request, PromptControl::yolo(true)).await;
        assert!(result.ok, "{}", result.stderr);
        let there = |file: &str| std::fs::remove_file(home.join(file)).is_ok();
        assert!(there("project/inside"), "{client}: nothing ran");
        assert_eq!(there("outside"), !has_wall, "{client}");
    }
}
