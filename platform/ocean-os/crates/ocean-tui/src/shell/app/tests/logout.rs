use super::connect::{Daemon, Fixture};
use super::*;
use serde_json::{json, Value};

const LIST: &str = "GET /v1/auth/providers";
const CLAUDE: &str = "Claude (Pro/Max plan)";

fn provider(id: &str, label: &str, stored: bool, source: Value, accounts: &[&str]) -> Value {
    let accounts = accounts
        .iter()
        .map(|account| json!({ "account": account, "status": "ready", "resets_in_secs": null }));
    json!({
        "provider": id, "label": label, "kind": "oauth", "status": "signed_in",
        "source": source, "stored": { "present": stored, "refreshable": stored },
        "accounts": accounts.collect::<Vec<_>>(), "login": null,
    })
}

fn list(daemon: &Daemon, claude: bool) {
    let source = |saved: bool| {
        if saved {
            json!("auth_file")
        } else {
            Value::Null
        }
    };
    let providers = json!([
        provider("claude", CLAUDE, claude, source(claude), &["main"]),
        provider(
            "codex",
            "Codex OAuth",
            true,
            json!("auth_file"),
            &["main", "2", ".codex home"]
        ),
        provider("chatgpt", "ChatGPT plan", false, Value::Null, &[]),
    ]);
    daemon.answers(LIST, json!({ "ok": true, "providers": providers }));
}

fn signed_out(removed: bool, provider: &str) -> Value {
    json!({ "ok": true, "removed": removed, "remote_revocation": provider, "message": "" })
}

/// `/logout` typed into the chat, with the list on the screen.
async fn opened() -> Fixture {
    let mut fixture = Fixture::new().await;
    list(&fixture.daemon, true);
    fixture.type_in("/logout\n");
    fixture.until("Codex OAuth").await;
    fixture
}

#[tokio::test]
async fn a_saved_login_is_signed_out_after_one_yes() {
    let mut fixture = opened().await;
    let card = fixture.card();
    for text in ["› Claude (Pro/Max plan) Codex OAuth Codex OAuth, account 2"] {
        assert!(card.contains(text), "{text}: {card}");
    }
    assert!(!card.contains("ChatGPT") && !card.contains(".codex home"));

    fixture.type_in("\n");
    let card = fixture.card();
    assert!(
        card.contains("Sign out of Claude (Pro/Max plan)?"),
        "{card}"
    );
    assert!(card.contains("sign in again with /login claude."), "{card}");
    fixture.at_once(KeyCode::Char('y'));
    fixture.type_in("n");
    assert!(fixture.daemon.asked().is_empty(), "nothing was agreed to");

    let route = "POST /v1/auth/providers/claude/logout";
    fixture
        .daemon
        .answers(route, signed_out(true, "not_required"));
    list(&fixture.daemon, false);
    fixture.type_in("\ny");
    let card = fixture.until("Signed out of Claude").await;
    assert!(card.contains("Ocean did not tell the provider."), "{card}");
    assert!(card.contains("› Codex OAuth"), "{card}");
    assert_eq!(fixture.daemon.asked(), [(route.to_string(), Value::Null)]);
    fixture.press(KeyCode::Esc);
    assert!(fixture.app.logout.is_none());
}

#[tokio::test]
async fn the_card_says_what_the_provider_and_the_daemon_said() {
    let route = "POST /v1/auth/providers/codex/logout?account=2";
    for (answer, said) in [
        (
            signed_out(true, "confirmed"),
            "account 2. The provider confirmed it.",
        ),
        (
            signed_out(true, "unconfirmed"),
            "the provider did not confirm it.",
        ),
        (
            signed_out(false, "not_required"),
            "Ocean had saved no login for Codex OAuth, account 2.",
        ),
    ] {
        let mut fixture = opened().await;
        fixture.daemon.answers(route, answer);
        fixture.press(KeyCode::Down);
        fixture.press(KeyCode::Down);
        fixture.type_in("\n");
        assert!(fixture.card().contains("again with /login codex 2."));
        fixture.type_in("y");
        fixture.until(said).await;
        assert_eq!(fixture.daemon.asked(), [(route.to_string(), Value::Null)]);
    }

    let mut fixture = opened().await;
    let route = "POST /v1/auth/providers/claude/logout";
    let message = "Ocean could not remove the login from its file.";
    fixture.daemon.refuses(route, "logout_failed", message);
    fixture.type_in("\ny");
    let card = fixture.until(message).await;
    assert!(
        card.contains(&format!("› {CLAUDE}")),
        "it is still there: {card}"
    );
}

#[tokio::test]
async fn without_the_owners_key_nothing_changes() {
    let mut fixture = opened().await;
    fixture.app.client.owner_key = "/nowhere/operator.key".into();
    fixture.type_in("\ny");
    fixture.until("Ocean did not accept the owner's key").await;
    assert!(fixture.daemon.asked().is_empty());
}

#[tokio::test]
async fn logins_of_other_programs_are_named_and_not_offered() {
    let mut fixture = Fixture::new().await;
    let mut unread = provider("chatgpt", "ChatGPT plan", false, Value::Null, &[]);
    unread["stored"] = json!({ "error": "auth_file_unreadable" });
    let providers = json!([
        provider("claude", CLAUDE, false, json!("claude_keychain"), &["main"]),
        provider("codex", "Codex OAuth", false, json!("codex_cli"), &["main"]),
        unread,
    ]);
    fixture
        .daemon
        .answers(LIST, json!({ "ok": true, "providers": providers }));
    fixture.type_in("/logout\n");
    let card = fixture.until("Ocean has saved no login.").await;
    for text in [
        "Claude (Pro/Max plan): Ocean uses the login of Claude Code. Sign out there.",
        "Codex OAuth: Ocean uses the login of the Codex program. Sign out there.",
        "ChatGPT plan: Ocean cannot read its file of logins.",
    ] {
        assert!(card.contains(text), "{text}: {card}");
    }
    fixture.type_in("\ny");
    assert!(fixture.daemon.asked().is_empty());
}

#[tokio::test]
async fn many_logins_follow_the_selected_one() {
    let mut fixture = Fixture::new().await;
    let labels: Vec<String> = (2..60).map(|n| n.to_string()).collect();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let codex = provider("codex", "Codex", true, json!("auth_file"), &labels);
    fixture
        .daemon
        .answers(LIST, json!({ "ok": true, "providers": [codex] }));
    fixture.type_in("/logout\n");
    fixture.until("› Codex").await;
    for _ in 0..80 {
        fixture.press(KeyCode::Down);
    }
    for (width, height) in [(80, 24), (44, 14)] {
        let screen = render_app_to_string(&mut fixture.app, width, height);
        assert!(screen.contains("› Codex, account 59"), "{screen}");
    }
}
