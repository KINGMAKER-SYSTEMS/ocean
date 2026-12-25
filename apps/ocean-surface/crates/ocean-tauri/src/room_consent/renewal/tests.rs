use super::*;
use crate::daemon_transport::test_support::*;
use crate::daemon_transport::DaemonTransport;

const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn room(id: &str, renewable: bool) -> Value {
    json!({
        "room_id": id, "room_name": format!("Room {id}"), "agent_member_id": "scout",
        "state": "changed", "renewable": renewable,
        "changed_files": [{"path": "agent.toml", "change": "changed"}],
        "added_capabilities": ["file_issue"], "removed_capabilities": [],
        "kept_grants": ["room_post"], "dropped_grants": ["web_fetch"],
    })
}

fn changes(rooms: Vec<Value>) -> Value {
    json!({
        "ok": true, "package_id": "scout", "display_name": "Scout",
        "definition_digest": DIGEST, "rooms": rooms,
    })
}

fn broker(port: u16, dir: &std::path::Path) -> ConsentBroker {
    let key = key_file(dir, 0o600);
    ConsentBroker::new(DaemonTransport::new(
        &format!("http://127.0.0.1:{port}"),
        key,
    ))
}

#[test]
fn it_approves_the_definition_and_the_rooms_that_the_dialog_showed() {
    let dir = tempfile::tempdir().unwrap();
    let shown = changes(vec![
        room("a", true),
        room("paused", false),
        room("b", true),
    ]);
    let done = json!({"ok": true, "rooms": [
        {"room_id": "a", "room_name": "Room a", "renewed": true, "error": null},
        {"room_id": "b", "room_name": "Room b", "renewed": false, "error": "room_owner_required"},
    ]});
    let (port, daemon) = fake_daemon(vec![
        Some(http("200 OK", &shown.to_string())),
        Some(http("200 OK", &done.to_string())),
    ]);
    let broker = broker(port, dir.path());
    let changes = broker.agent_changes("scout").unwrap();
    let (title, message) = changes.dialog_text();
    assert_eq!(title, "Scout");
    for line in [
        "Changed files: agent.toml (changed)",
        "Newly asks for (stays off): file_issue",
        "Loses: web_fetch",
        "  Room a: room_post",
        "  Room b: room_post",
    ] {
        assert!(message.contains(line), "{line}: {message}");
    }
    assert!(message.contains(DIGEST) && !message.contains("paused"));

    let outcome = broker.renew_agent(&changes);
    assert_eq!(outcome.state, OutcomeState::Applied);
    assert_eq!(outcome.rooms.len(), 2);
    let seen = daemon.join().unwrap();
    assert!(seen[0].starts_with("GET /v1/rooms/agents/scout/renewal HTTP/1.1\r\n"));
    assert!(!seen[0].to_lowercase().contains("x-ocean-operator"));
    assert!(seen[1].starts_with("POST /v1/rooms/agents/scout/renewal HTTP/1.1\r\n"));
    assert!(seen[1].to_lowercase().contains("x-ocean-operator"));
    assert_eq!(
        json_body(&seen[1]),
        json!({"expected_definition_digest": DIGEST, "room_ids": ["a", "b"]})
    );
}

#[test]
fn a_room_name_cannot_write_a_line_of_the_dialog() {
    let mut hostile = room("a", true);
    hostile["room_name"] = json!("x\nDigest: sha256:other");
    let changes: Changes = serde_json::from_value(changes(vec![hostile])).unwrap();
    let (_, message) = changes.dialog_text();
    assert_eq!(message.matches("\nDigest: ").count(), 1, "{message}");
}

#[test]
fn nothing_to_approve_and_refusals_change_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (port, daemon) = fake_daemon(vec![
        Some(http("200 OK", &changes(vec![room("a", false)]).to_string())),
        Some(http(
            "409 Conflict",
            r#"{"ok":false,"error":"definition_digest_mismatch"}"#,
        )),
        None,
    ]);
    let broker = broker(port, dir.path());
    assert_eq!(
        broker.agent_changes("scout").unwrap_err(),
        "nothing_to_renew"
    );
    assert_eq!(broker.agent_changes("../x").unwrap_err(), "invalid_request");
    let shown: Changes = serde_json::from_value(changes(vec![room("a", true)])).unwrap();
    let refused = broker.renew_agent(&shown);
    assert_eq!(refused.state, OutcomeState::Refused);
    assert_eq!(refused.code.as_deref(), Some("definition_digest_mismatch"));
    assert_eq!(broker.renew_agent(&shown).state, OutcomeState::Unknown);
    assert_eq!(daemon.join().unwrap().len(), 3);
}
