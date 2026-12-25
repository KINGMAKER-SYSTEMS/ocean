use super::session_goal::{bytes, goal_runtime, turn_in, Requests};
use super::session_inspect::git;
use super::*;

fn last_text(request: &ocean_protocol::Context) -> &str {
    let Some(Message::User { content, .. }) = request.messages.last() else {
        panic!("the request must end with the user's message");
    };
    content[0].as_text().unwrap()
}

/// A provider caches a request from its first byte, and Claude and DeepSeek
/// share that cache between chats. So neither a commit nor another worktree may
/// change a byte of the system prompt or the tools; the message says where the
/// turn works, and people never see it.
#[tokio::test]
async fn a_commit_and_another_worktree_leave_the_system_prompt_as_it_was() {
    let config = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let work = work.path().canonicalize().unwrap();
    let (one, two) = (work.join("one"), work.join("two"));
    std::fs::create_dir_all(one.join("src")).unwrap();
    std::fs::write(one.join("AGENTS.md"), "Root rules.").unwrap();
    std::fs::write(one.join("src/AGENTS.md"), "Source rules.").unwrap();
    git(&one, &["init", "-q", "-b", "main"]);
    git(&one, &["add", "."]);
    git(&one, &["commit", "-q", "-m", "start"]);
    let add = ["worktree", "add", "-q", "-b", "other"];
    git(&one, &[&add[..], &[two.to_str().unwrap()]].concat());
    git(&two, &["commit", "-q", "--allow-empty", "-m", "elsewhere"]);

    let requests = Arc::new(Requests::default());
    let mut rt = goal_runtime(config.path(), &requests);
    let memory = config.path().join("memory.sqlite");
    rt.memory_factory = Some(memory_tools::MemoryToolsFactory::open(&memory).unwrap());
    let (chat, other_chat) = (SessionId::new_v4(), SessionId::new_v4());
    let line = |root: &Path, branch: &str| {
        format!(
            "[TUI] [workspace: cwd {} | root {} | branch {branch} @ {}]\n",
            root.join("src").display(),
            root.display(),
            git(root, &["rev-parse", "--short", "HEAD"])
        )
    };
    let mut lines = vec![line(&one, "main")];
    turn_in(&rt, chat, "first ask", "tui", &one.join("src")).await;
    git(&one, &["commit", "-q", "--allow-empty", "-m", "next"]);
    lines.push(line(&one, "main"));
    turn_in(&rt, chat, "second\n\nask", "tui", &one.join("src")).await;
    lines.push(line(&two, "other"));
    turn_in(&rt, other_chat, "third ask", "tui", &two.join("src")).await;

    let requests = requests.0.lock().unwrap();
    let prompt = requests[0].system_prompt.as_deref().unwrap();
    for rules in [
        "----- src/AGENTS.md -----\nSource rules.",
        "----- AGENTS.md -----\nRoot rules.",
    ] {
        assert!(prompt.contains(rules), "{prompt}");
    }
    assert!(!requests[0].tools.is_empty());
    for request in &requests[1..] {
        assert_eq!(request.system_prompt.as_deref(), Some(prompt));
        assert_eq!(bytes(&request.tools), bytes(&requests[0].tools));
    }
    let sent = &requests[0].messages;
    assert_eq!(bytes(&requests[1].messages[..sent.len()]), bytes(sent));
    let asked = ["first ask", "second\n\nask", "third ask"];
    for ((request, line), asked) in requests.iter().zip(&lines).zip(asked) {
        assert_eq!(last_text(request), format!("{line}{asked}"));
    }

    let detail = rt.session_detail(chat).unwrap();
    assert_eq!(detail.title, "first ask");
    let shown = detail.transcript.iter().filter(|row| row.role == "user");
    let shown: Vec<_> = shown.map(|row| row.text.as_str()).collect();
    assert_eq!(shown, asked[..2]);
    assert_eq!(rt.search_history("ask", None).unwrap().len(), 3);
    assert!(rt.search_history("workspace", None).unwrap().is_empty());
}
