use super::*;
use ocean_protocol::{AssistantMessage, StopReason};
use serde_json::json;

fn answer(text: &str) -> Message {
    Message::Assistant(AssistantMessage {
        content: vec![Content::text(text)],
        api: "test".into(),
        provider: "test".into(),
        model: "test".into(),
        usage: Usage::default(),
        stop_reason: StopReason::Stop,
        error_message: None,
        native_run: None,
        timestamp: 0,
    })
}

/// A chat of `client` with this many messages, each of them answered.
fn chat(client: Option<&str>, messages: usize) -> Session {
    let mut session = Session::new_with_route(SessionId::new_v4(), "glm-5.4".into(), "glm".into());
    session.client_type = client.map(str::to_owned);
    session.effective_model = Some("glm-5.4".into());
    session.effective_provider = Some("glm".into());
    session.ensure_title("the first words");
    type_in(&mut session, messages);
    session
}

fn type_in(session: &mut Session, messages: usize) {
    for n in 0..messages {
        session
            .messages
            .push(Message::user_text(format!("message {n}")));
        session.messages.push(answer("done"));
    }
}

fn is_due(session: &mut Session) -> bool {
    TitleCall::due(session).is_some()
}

#[test]
fn a_chat_pays_for_two_titles_at_most() {
    let mut session = chat(Some("tui"), 0);
    let mut due_at = Vec::new();
    for messages in 1..=20 {
        type_in(&mut session, 1);
        if is_due(&mut session) {
            due_at.push(messages);
        }
        // Whatever becomes of the call, the same answer asks for no other one.
        assert!(!is_due(&mut session));
    }
    assert_eq!(due_at, [1, SECOND_TITLE_AT]);

    // Not even when a compaction leaves only a few messages, or after a restart.
    session.messages.truncate(2);
    assert!(!is_due(&mut session));
    let saved = serde_json::to_string(&session).unwrap();
    let mut session: Session = serde_json::from_str(&saved).unwrap();
    type_in(&mut session, 5);
    assert!(!is_due(&mut session));
    // The chat that goes on for it has had them too.
    let mut next = Session::new_continuation(SessionId::new_v4(), &session);
    next.effective_model = session.effective_model;
    next.effective_provider = session.effective_provider;
    type_in(&mut next, 1);
    assert!(!is_due(&mut next));
}

#[test]
fn a_long_chat_from_before_gets_one_title() {
    let mut session = chat(Some("tui"), 40);
    let mut saved = serde_json::to_value(&session).unwrap();
    saved.as_object_mut().unwrap().remove("title_calls");
    session = serde_json::from_value(saved).unwrap();
    assert!(is_due(&mut session));
    type_in(&mut session, 1);
    assert!(!is_due(&mut session));
}

#[test]
fn only_chats_that_a_person_leads_get_a_title() {
    for client in ["tui", "surface-web", "call-voice", "agentsworld-chat"] {
        assert!(is_due(&mut chat(Some(client), 1)), "{client}");
    }
    for client in [
        "factory",
        "factory-console",
        "agentsworld-thread",
        "cli",
        "headless",
        "heartbeat",
        "ocean-subagent",
        "room",
        "ocean-room/abc",
        "somebody-else",
    ] {
        for messages in [1, 6] {
            assert!(!is_due(&mut chat(Some(client), messages)), "{client}");
        }
    }
    assert!(!is_due(&mut chat(None, 6)));

    let mut in_a_room = chat(Some("tui"), 1);
    in_a_room.room_session = true;
    assert!(!is_due(&mut in_a_room));
    let mut at_the_factory = chat(Some("tui"), 1);
    at_the_factory.cwd = Some("/home/me/factory/worktrees/owner/repo/7".into());
    assert!(!is_due(&mut at_the_factory));
}

#[test]
fn a_title_from_a_person_costs_no_call() {
    let mut session = chat(Some("tui"), 1);
    session.set_user_title("My own name");
    assert!(!is_due(&mut session));
    // A saved title of unknown origin counts as a person's.
    let mut saved = serde_json::to_value(chat(Some("tui"), 1)).unwrap();
    saved.as_object_mut().unwrap().remove("title_source");
    assert!(!is_due(&mut serde_json::from_value(saved).unwrap()));
}

#[test]
fn the_call_goes_to_the_model_that_answered() {
    let mut session = chat(Some("tui"), 1);
    // The person chose GLM, and DeepSeek stood in for it.
    session.effective_provider = Some("deepseek".into());
    session.effective_model = Some("deepseek-flash".into());
    let call = TitleCall::due(&mut session).unwrap();
    assert_eq!(
        (call.provider.as_str(), call.model.as_str()),
        ("deepseek", "deepseek-flash")
    );

    // On a mesh the name of the computer is only in the chat's own choice.
    let mut session = chat(Some("tui"), 1);
    session.set_model("llama@studio".into(), "mesh".into());
    session.effective_provider = Some("mesh".into());
    session.effective_model = Some("llama".into());
    let call = TitleCall::due(&mut session).unwrap();
    assert_eq!(call.model, "llama@studio");
}

#[test]
fn the_excerpt_holds_what_was_typed_and_the_last_answer() {
    let messages = [
        Message::user_text(
            "<!--earlier-->\nThis chat moved to a fresh session.\n<!--/earlier-->\nship the patch",
        ),
        answer("I read the code first"),
        Message::runtime_note("3 more rounds."),
        Message::user_text("[TUI] what about the linter"),
        answer("it is green"),
    ];
    assert_eq!(
        excerpt(&messages),
        "User: ship the patch\n\nUser: what about the linter\n\nAssistant: it is green"
    );

    let long = "word ".repeat(500);
    let many: Vec<_> = (0..20).map(|_| Message::user_text(&long)).collect();
    let marks = "User: ".len() + "\n\n".len();
    let parts = EXCERPT_MAX_CHARS / MESSAGE_MAX_CHARS;
    assert!(excerpt(&many).chars().count() <= EXCERPT_MAX_CHARS + parts * marks);
    assert_eq!(excerpt(&[]), "");
}

#[test]
fn a_written_title_becomes_short_and_plain() {
    for (reply, title) in [
        ("\n  Fix login\n bug", "Fix login bug"),
        ("\"Quoted title.\"", "Quoted title"),
        ("**Next steps:**", "Next steps"),
        ("# Why?!", "Why"),
        ("a   b\tc", "a b c"),
        ("Red \u{1b}[31malert", "Red [31malert"),
        (
            "one two three four five six seven eight",
            "one two three four five six seven",
        ),
    ] {
        assert_eq!(cleaned(reply).as_deref(), Some(title));
    }
    assert_eq!(cleaned(&"x".repeat(500)).unwrap().chars().count(), 71);
    for reply in ["", "  \n ", "\"...\""] {
        assert_eq!(cleaned(reply), None);
    }
}

#[test]
fn a_written_title_replaces_only_first_words() {
    let mut session = chat(Some("tui"), 1);
    let updated_ms = session.updated_ms;
    let title = session.take_written_title("\"Ship the patch.\"");
    assert_eq!(title.as_deref(), Some("Ship the patch"));
    assert_eq!(session.title_source, Some(TitleSource::Auto));
    assert_eq!(
        session.updated_ms, updated_ms,
        "a title is no news in a chat"
    );
    assert_eq!(session.take_written_title("Ship the patch"), None);
    assert_eq!(session.take_written_title("..."), None);
    assert_eq!(session.title.as_deref(), Some("Ship the patch"));

    session.set_user_title("My own name");
    assert_eq!(session.take_written_title("Another name"), None);
    assert_eq!(session.title.as_deref(), Some("My own name"));
    assert_eq!(json!(session.title_source), json!("user"));
}
