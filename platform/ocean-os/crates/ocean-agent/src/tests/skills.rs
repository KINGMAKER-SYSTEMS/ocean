use super::session_goal::{bytes, goal_runtime, Requests};
use super::*;
use crate::dead_disk::DeadDisk;
use ocean_protocol::{AssistantMessageEvent, AssistantMessageEventStream, Context, StreamOptions};
use serde_json::json;
use std::sync::Mutex;

/// Opens the skill in the first round of each turn, then answers.
#[derive(Default)]
struct Opener(Mutex<Vec<Context>>);

#[async_trait]
impl ocean_protocol::Provider for Opener {
    async fn stream(
        &self,
        _: &Model,
        context: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let mut requests = self.0.lock().unwrap();
        requests.push(context.clone());
        let mut message = scripted_assistant("done");
        if !requests.len().is_multiple_of(2) {
            message.stop_reason = StopReason::ToolUse;
            message.content = vec![Content::ToolCall {
                id: format!("call-{}", requests.len()),
                name: "read".into(),
                arguments: json!({"path": "skill://zorp-widget"}),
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

/// The project's own workflows are read as well, but not on such a disk.
#[tokio::test]
async fn whoever_looks_for_skills_hears_of_a_dead_disk() {
    let config = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let project = project.path().join("dead-skills");
    std::fs::create_dir(&project).unwrap();
    let disk = DeadDisk::with("/dead-skills");
    let look = || {
        let brief = ocean_skills::TurnBrief {
            cwd: Some(project.display().to_string()),
            ..Default::default()
        };
        crate::skills::choose(config.path(), brief, |index, brief| {
            let problems = index.diagnostics().iter();
            let problems: Vec<_> = problems.map(|it| it.diagnostic.clone()).collect();
            (problems, brief.cwd.clone())
        })
    };
    let silent = "the disk with this folder does not answer".to_owned();
    let (problems, cwd) = look().await;
    assert!(problems.contains(&silent) && cwd.is_none(), "{problems:?}");
    drop(disk);
    ocean_spawn::folder::look_at(&project).await.unwrap();
    let (problems, cwd) = look().await;
    assert!(!problems.contains(&silent) && cwd.is_some(), "{problems:?}");
}

/// A chat hears of a skill once and opens it by its address. When the skill
/// changes, nothing that was sent before does.
#[tokio::test]
async fn a_turn_hears_of_a_skill_and_opens_it() {
    let config = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let project = project.path().canonicalize().unwrap();
    let file = project.join("skills/zorp-widget/SKILL.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let text =
        |body: &str| format!("---\nname: Zorp Widget\ndescription: Use {body}\n---\n{body}\n");
    std::fs::write(&file, text("the first way")).unwrap();
    let codex = [crate::ProjectSource::Codex];
    crate::skills::trust(config.path(), &project, &codex).unwrap();

    let opener = Arc::<Opener>::default();
    let mut runtime = goal_runtime(config.path(), &Arc::<Requests>::default());
    runtime.set_test_turn_provider(opener.clone());
    let chat = SessionId::new_v4();
    let ask = |asked: &'static str, control: PromptControl| {
        let mut request = prompt_req(&format!("Guidance about docker.\n\n{asked}"), Some(chat));
        request.cwd = project.display().to_string();
        request.client_type = Some("tui".into());
        let control = control.with_display_title(Some(asked.into()));
        runtime.prompt(request, control)
    };
    let hinted = || PromptControl::yolo(true).with_skill_hints(true);
    assert!(ask("build a zorp widget", hinted()).await.ok);
    std::fs::write(&file, text("the second way")).unwrap();
    crate::skills::library().refresh(&crate::skills::roots(config.path(), Some(&project)));
    assert!(ask("another zorp widget", hinted()).await.ok);

    let requests = opener.0.lock().unwrap();
    let hint = "- skill://zorp-widget: Use the first way\\n\\nGuidance about docker.";
    let held: Vec<_> = requests
        .iter()
        .map(|request| bytes(&request.messages))
        .map(|sent| {
            (
                sent.matches(hint).count(),
                sent.matches("- skill://").count(),
            )
        })
        .collect();
    assert_eq!(held, [(1, 1); 4]);
    let opened = |request: &Context| {
        let Some(Message::ToolResult(result)) = request.messages.last() else {
            panic!("the skill comes last")
        };
        result.content[0].as_text().unwrap().to_owned()
    };
    assert!(opened(&requests[1]).ends_with("the first way\n"));
    assert!(opened(&requests[3]).ends_with("the second way\n"));
    for pair in requests.windows(2) {
        assert_eq!(pair[1].system_prompt, pair[0].system_prompt);
        let sent = &pair[0].messages;
        assert_eq!(bytes(&pair[1].messages[..sent.len()]), bytes(sent));
    }
    let detail = runtime.session_detail(chat).unwrap();
    let shown = detail
        .transcript
        .iter()
        .any(|row| row.text.contains("- skill://"));
    assert!(!shown, "a person did not write it");
}

/// Without `read` an address leads nowhere, and only the daemon asks for hints.
#[tokio::test]
async fn an_agent_that_cannot_open_a_skill_hears_of_none() {
    let config = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let project = project.path().canonicalize().unwrap();
    let file = project.join("skills/zorp-widget/SKILL.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "# Zorp Widget").unwrap();
    let codex = [crate::ProjectSource::Codex];
    crate::skills::trust(config.path(), &project, &codex).unwrap();

    let requests = Arc::<Requests>::default();
    let runtime = goal_runtime(config.path(), &requests);
    let hinted = || PromptControl::yolo(true).with_skill_hints(true);
    for (control, hints) in [
        (hinted(), 1),
        (hinted().with_tool_allowlist(vec!["read".into()]), 1),
        (hinted().with_tool_allowlist(vec!["bash".into()]), 0),
        (hinted().without_tools(), 0),
        (PromptControl::yolo(true), 0),
    ] {
        let mut request = prompt_req("build a zorp widget", None);
        request.cwd = project.display().to_string();
        assert!(runtime.prompt(request, control).await.ok);
        let sent = bytes(&requests.0.lock().unwrap().last().unwrap().messages);
        assert_eq!(sent.matches("- skill://zorp-widget").count(), hints);
    }
}
