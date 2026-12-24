use super::session_goal::{bytes, goal_runtime, latest_user_text, turn, Requests};
use super::*;
use ocean_protocol::Context;
use ocean_runtime::context_checkpoint::{CHECKPOINT, REWIND};

/// Sends "go on" to one new chat from each of `senders` in turn. Returns what
/// the model was asked and the name the chat had after each.
async fn chat(senders: &[&str]) -> Vec<(Context, String)> {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(Requests::default());
    let rt = goal_runtime(dir.path(), &requests);
    let id = SessionId::new_v4();
    let mut names = Vec::new();
    for sender in senders {
        turn(&rt, id, "go on", sender).await;
        names.push(rt.session_detail(id).unwrap().client_type.unwrap());
    }
    let requests = std::mem::take(&mut *requests.0.lock().unwrap());
    assert_eq!(requests.len(), names.len());
    requests.into_iter().zip(names).collect()
}

fn names(turns: &[(Context, String)]) -> Vec<&str> {
    turns.iter().map(|(_, name)| name.as_str()).collect()
}

/// The cached start of the prompt is the system prompt and the tools, so a
/// wake must not change a byte of either.
#[tokio::test]
async fn a_wake_changes_nothing_in_the_chat_it_arrives_in() {
    for name in [
        "tui",
        "surface-web",
        "agentsworld-chat",
        "agentsworld-thread",
    ] {
        let turns = chat(&[name, "agentsworld-wake", "ocean-daemon-restart", name]).await;
        assert_eq!(names(&turns), [name; 4]);
        let text = format!("[{}] go on", clients::client(Some(name)).flag);
        let (first, _) = &turns[0];
        for (request, _) in &turns {
            assert_eq!(latest_user_text(request), text);
            assert_eq!(request.system_prompt, first.system_prompt);
            assert_eq!(bytes(&request.tools), bytes(&first.tools));
        }
    }
}

/// A person who moves to the phone takes the chat along, and its text changes
/// once. A program speaks with its own text and leaves the chat where it is.
#[tokio::test]
async fn only_a_persons_client_moves_a_persons_chat() {
    let phone = "surface-mobile";
    let turns = chat(&[
        "tui",
        phone,
        phone,
        "heartbeat",
        "cli",
        "factory-console",
        phone,
    ])
    .await;
    assert_eq!(
        names(&turns),
        ["tui", phone, phone, phone, phone, phone, phone]
    );
    let texts: Vec<String> = turns
        .iter()
        .map(|(request, _)| latest_user_text(request))
        .collect();
    assert_eq!(
        texts,
        [
            "[TUI] go on",
            &(compose_surface_switch_notice("MOBL", "TUI") + "[MOBL] go on"),
            "[MOBL] go on",
            "[?] go on",
            "[CLI] go on",
            "[?] go on",
            "[MOBL] go on",
        ]
    );
    let has_the_phones_text: Vec<bool> = turns
        .iter()
        .map(|(request, _)| request.system_prompt == turns[1].0.system_prompt)
        .collect();
    assert_eq!(
        has_the_phones_text,
        [false, true, true, false, false, false, true]
    );
}

#[tokio::test]
async fn typing_in_a_background_chat_makes_it_the_persons() {
    let (thread, person) = ("agentsworld-thread", "agentsworld-chat");
    let turns = chat(&[thread, person, "agentsworld-wake", thread]).await;
    assert_eq!(names(&turns), [thread, person, person, person]);
}

#[tokio::test]
async fn the_rewind_tools_follow_the_client() {
    for (name, offered) in [
        ("tui", true),
        ("acp-zed", true),
        ("agentsworld-chat", true),
        ("agentsworld-thread", false),
        ("factory-console", false),
        ("surface-web", false),
        ("leo-voice", false),
    ] {
        let (request, _) = chat(&[name]).await.remove(0);
        for tool in [CHECKPOINT, REWIND] {
            let has = request.tools.iter().any(|t| t.name == tool);
            assert_eq!(has, offered, "{tool} for {name}");
        }
    }
}
