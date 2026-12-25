use super::session_goal::{bytes, goal_runtime, latest_user_text, turn, Requests};
use super::*;
use ocean_core::clients::{ClientProfile, ProfileSource};
use ocean_protocol::Context;
use ocean_runtime::context_checkpoint::{CHECKPOINT, REWIND};

/// Sends "go on" to one new chat from each of `senders` in turn. Returns what
/// the model was asked and what the chat's detail said after each.
async fn chat(senders: &[&str]) -> Vec<(Context, SessionDetail)> {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(Requests::default());
    let rt = goal_runtime(dir.path(), &requests);
    let id = SessionId::new_v4();
    let mut details = Vec::new();
    for sender in senders {
        turn(&rt, id, "go on", sender).await;
        details.push(rt.session_detail(id).unwrap());
    }
    let requests = std::mem::take(&mut *requests.0.lock().unwrap());
    assert_eq!(requests.len(), details.len());
    requests.into_iter().zip(details).collect()
}

fn names(turns: &[(Context, SessionDetail)]) -> Vec<&str> {
    turns
        .iter()
        .map(|(_, detail)| detail.client_type.as_deref().unwrap())
        .collect()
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
        let wakes = ["agentsworld-wake", "ocean-daemon-restart", "ocean-wake"];
        let turns = chat(&[&[name][..], &wakes, &[name]].concat()).await;
        assert_eq!(names(&turns), [name; 5]);
        let text = format!("[{}] go on", clients::client(Some(name)).flag);
        let (first, before) = &turns[0];
        for (request, detail) in &turns {
            assert_eq!(latest_user_text(request), text);
            assert_eq!(request.system_prompt, first.system_prompt);
            assert_eq!(bytes(&request.tools), bytes(&first.tools));
            assert_eq!(detail.client_profile, before.client_profile);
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

/// The switch line prints flags only. Between two clients with the same one it
/// would say nothing, and the chat would keep it for good.
#[tokio::test]
async fn a_move_between_clients_with_the_same_flag_writes_no_switch_line() {
    let person = "agentsworld-chat";
    for before in ["factory-console", "agentsworld-thread"] {
        let turns = chat(&[before, person]).await;
        assert_eq!(names(&turns), [before, person]);
        assert_eq!(latest_user_text(&turns[1].0), "[?] go on", "{before}");
        assert_ne!(turns[0].0.system_prompt, turns[1].0.system_prompt);
    }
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

#[tokio::test]
async fn a_turn_tells_the_agent_about_its_client_and_records_what_it_told() {
    let new = std::iter::once("tomorrow");
    for name in clients::CLIENTS.iter().map(|row| row.name).chain(new) {
        let client = clients::client(Some(name));
        let (request, detail) = chat(&[name]).await.remove(0);
        let system = request.system_prompt.unwrap();
        let section = system
            .split_once("\n\n## Current client\n\n")
            .map(|(_, section)| section);
        let recorded = detail.client_profile.map(|told| (told.name, told.source));
        if client.text.is_empty() {
            assert_eq!((section, recorded), (None, None), "{name}");
            continue;
        }
        assert!(section.unwrap().starts_with(client.text.trim()), "{name}");
        let told = (client.name.to_owned(), ProfileSource::BuiltIn);
        assert_eq!(recorded, Some(told));
    }
}

/// Whoever runs Ocean may write a client's text. The next turn reads it, and
/// the chat's detail tells it from Ocean's own and from what stood there before.
#[tokio::test]
async fn an_edited_file_reaches_the_next_turn_and_its_record() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("assistants/TUI/system.md");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let requests = Arc::new(Requests::default());
    let rt = goal_runtime(dir.path(), &requests);
    let id = SessionId::new_v4();
    let mut profiles: Vec<ClientProfile> = Vec::new();
    for text in ["", "A display on the wall.", "A display in the hall."] {
        std::fs::write(&file, text).unwrap();
        turn(&rt, id, "go on", "tui").await;
        let request = requests.0.lock().unwrap().pop().unwrap();
        assert!(request.system_prompt.unwrap().contains(text));
        profiles.push(rt.session_detail(id).unwrap().client_profile.unwrap());
    }
    let sources: Vec<_> = profiles.iter().map(|profile| profile.source).collect();
    use ProfileSource::{BuiltIn, File};
    assert_eq!(sources, [BuiltIn, File, File]);
    assert!(profiles.iter().all(|profile| profile.name == "tui"));
    assert!(profiles[0].hash != profiles[1].hash && profiles[1].hash != profiles[2].hash);
}

/// Chats move both ways between versions of Ocean. One without the record
/// loads, and a record this version cannot read costs only itself.
#[test]
fn a_chat_loads_without_a_record_it_can_read() {
    let id = SessionId::new_v4();
    let chat = session::Session::new_with_route(id, "m".into(), "p".into());
    let mut stored = serde_json::to_value(chat).unwrap();
    assert_eq!(stored.get("client_profile"), None);
    let later = serde_json::json!({"name": "tui", "source": "trial", "hash": "0a1b2c3d"});
    for record in [None, Some(later)] {
        if let Some(record) = record {
            stored["client_profile"] = record;
        }
        let chat: session::Session = serde_json::from_value(stored.clone()).unwrap();
        assert_eq!((chat.id, chat.client_profile), (id, None));
    }
}
