use super::connect::{access, Daemon, Fixture};
use super::*;
use crate::shell::app::devices::DevicesAction;
use serde_json::{json, Value};

const LIST: &str = "GET /v1/devices";
const TURN_OFF: &str = "POST /v1/devices/access";

fn device(id: &str, name: &str, send: bool, hours: i64) -> Value {
    let now = chrono::Utc::now();
    json!({
        "id": id, "name": name, "send": send, "sign_in": "ana@example.com",
        "last_seen_at": now - chrono::TimeDelta::hours(hours),
        "ends_at": "2027-03-24T10:30:00Z",
    })
}

fn list(daemon: &Daemon, access: Value, devices: Value) {
    let now = json!({
        "ok": true, "access": access, "devices": devices, "waiting": null, "code_ends_at": null,
    });
    daemon.answers(LIST, now);
}

async fn opened(access: Value, devices: Value) -> Fixture {
    let mut fixture = Fixture::new().await;
    list(&fixture.daemon, access, devices);
    fixture.app.dispatch(Action::Devices(DevicesAction::Open));
    fixture.until("Phone access:").await;
    fixture
}

fn two() -> Value {
    json!([
        device("d1", "Ana's phone", true, 0),
        device("d2", "Work laptop", false, 60)
    ])
}

#[tokio::test]
async fn the_list_says_what_each_device_may_do() {
    let mut fixture = opened(access(true), two()).await;
    let card = fixture.card();
    for text in [
        "› Ana's phone may send, used in the last hour, ends 24 Mar 2027",
        "Work laptop reads and approves, last used 2 days ago, ends 24 Mar 2027",
        "Lost one? Remove it here and in Tailscale as well.",
        "Phone access: on. Press o to turn it off for all.",
    ] {
        assert!(card.contains(text), "{text}: {card}");
    }
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Down);
    fixture.type_in("\n");
    let card = fixture.card();
    for text in [
        "Work laptop It may read and approve, but not send.",
        "Signed in to Tailscale as ana@example.com. Last used 2 days ago.",
        "ends on 24 Mar 2027, or after 30 days without use.",
        "s let it send",
    ] {
        assert!(card.contains(text), "{text}: {card}");
    }
    for _ in 0..2 {
        assert!(fixture.app.devices.is_some());
        fixture.press(KeyCode::Esc);
    }
    assert!(fixture.app.devices.is_none());
    assert!(fixture.daemon.asked().is_empty());
}

/// Ocean writes the last use down only once an hour, so the list must not sound
/// more exact than it is.
#[tokio::test]
async fn the_last_use_is_as_exact_as_ocean_knows_it() {
    for (hours, text) in [
        (0, "used in the last hour"),
        (1, "used in the last 2 hours"),
        (22, "used in the last 23 hours"),
        (23, "last used a day ago"),
        (24 * 9, "last used 9 days ago"),
    ] {
        let mut fixture = opened(access(true), json!([device("d", "d", true, hours)])).await;
        let card = fixture.card();
        assert!(card.contains(text), "{hours}: {card}");
    }
}

#[tokio::test]
async fn sending_is_turned_on_with_a_yes_and_off_at_once() {
    let mut fixture = opened(access(true), two()).await;
    let route = "PATCH /v1/devices/d2";
    fixture.daemon.answers(route, json!({ "ok": true }));
    fixture.press(KeyCode::Down);
    fixture.type_in("\ns");
    let card = fixture.card();
    assert!(card.contains("Let Work laptop send? Sending means it can run any command on this"));
    fixture.type_in("n");
    assert!(fixture.daemon.asked().is_empty());

    let sends = json!([
        device("d1", "Ana's phone", true, 0),
        device("d2", "Work laptop", true, 60)
    ]);
    list(&fixture.daemon, access(true), sends);
    fixture.type_in("sy");
    fixture.until("Work laptop may send now.").await;
    let card = fixture.card();
    assert!(card.contains("It may read, approve and send."), "{card}");
    let on = (route.to_string(), json!({ "send": true }));
    assert_eq!(fixture.daemon.asked(), [on]);

    list(&fixture.daemon, access(true), two());
    fixture.type_in("s");
    let card = fixture.until("Work laptop may no longer send.").await;
    assert!(card.contains("Work that it started goes on."), "{card}");
    let off = (route.to_string(), json!({ "send": false }));
    assert_eq!(fixture.daemon.asked(), [off]);
}

#[tokio::test]
async fn removing_the_last_device_offers_to_turn_access_off() {
    let mut fixture = opened(access(true), two()).await;
    fixture
        .daemon
        .answers("DELETE /v1/devices/d1", json!({ "ok": true }));
    fixture
        .daemon
        .answers("DELETE /v1/devices/d2", json!({ "ok": true }));
    fixture.type_in("\nr");
    let card = fixture.card();
    for text in [
        "Remove Ana's phone? It is cut off at once.",
        "Lost it? Remove it in Tailscale as well.",
        "y yes · n no",
    ] {
        assert!(card.contains(text), "{text}: {card}");
    }
    // The keys of a person who still types do not answer it.
    fixture.at_once(KeyCode::Char('y'));
    fixture.type_in("n");
    assert!(fixture.daemon.asked().is_empty());

    let laptop = json!([device("d2", "Work laptop", false, 60)]);
    list(&fixture.daemon, access(true), laptop);
    fixture.type_in("ry");
    let card = fixture.until("Ana's phone is removed.").await;
    assert!(card.contains("› Work laptop"), "{card}");
    let gone = ("DELETE /v1/devices/d1".to_string(), Value::Null);
    assert_eq!(fixture.daemon.asked(), [gone]);

    list(&fixture.daemon, access(true), json!([]));
    fixture.type_in("\nry");
    fixture.until("Turn phone access off as well?").await;
    fixture.daemon.asked();
    // The same key, still held, repeats after more than half a second.
    fixture.press_after(Duration::from_millis(700), KeyCode::Char('y'));
    fixture.at_once(KeyCode::Char('y'));
    let card = fixture.card();
    assert!(
        card.contains("Turn phone access off as well? One moment, then press the key again."),
        "{card}"
    );
    assert!(!fixture.app.card_tick(), "the card stays as it is");
    // The keys come back by themselves.
    fixture
        .app
        .devices
        .as_mut()
        .unwrap()
        .attention
        .resting_since = Instant::now().checked_sub(Duration::from_secs(1));
    assert!(fixture
        .app
        .on_tick(Instant::now(), chrono::DateTime::UNIX_EPOCH));
    let card = fixture.card();
    assert!(card.contains("as well? y yes · n no"), "{card}");
    list(&fixture.daemon, access(false), json!([]));
    fixture.type_in("y");
    let card = fixture.until("Phone access: off.").await;
    assert!(card.contains("No device is connected."), "{card}");
    let off = (TURN_OFF.to_string(), json!({ "on": false }));
    assert_eq!(fixture.daemon.asked(), [off]);
}

#[tokio::test]
async fn a_machine_stands_in_the_list_and_is_removed_with_what_is_left_to_do() {
    let mut fixture = Fixture::new().await;
    let now = |machines: Value| {
        json!({
            "ok": true, "access": access(true), "devices": [device("d1", "Ana's phone", true, 0)],
            "machines": machines, "joining": null, "waiting": null, "code_ends_at": null,
        })
    };
    let machine = json!([{
        "id": "m1", "name": "render", "user": "gardener", "host": "192.0.2.1", "port": 22,
        "sign_in": "tag:server", "last_seen_at": chrono::Utc::now(),
    }]);
    fixture.daemon.answers(LIST, now(machine));
    fixture.app.dispatch(Action::Devices(DevicesAction::Open));
    let row = "render a machine, account gardener, used in the last hour";
    fixture.until(row).await;
    fixture.press(KeyCode::Down);
    fixture.press(KeyCode::Down);
    // A machine has no right to send, so `s` asks nothing.
    fixture.type_in("\ns");
    let card = fixture.card();
    for text in [
        "Signed in to Tailscale as tag:server.",
        "r remove · esc back",
    ] {
        assert!(card.contains(text), "{text}: {card}");
    }
    assert!(!card.contains("send"), "{card}");
    fixture.type_in("r");
    let card = fixture.card();
    assert!(
        card.contains("Remove render? Ocean can then ask it for nothing."),
        "{card}"
    );
    let to_do = "Run on that machine: ~/.ocean-gate/gate m1 leave";
    let gone = "DELETE /v1/devices/m1";
    fixture
        .daemon
        .answers(gone, json!({ "ok": true, "message": to_do }));
    fixture.daemon.answers(LIST, now(json!([])));
    fixture.type_in("y");
    let card = fixture.until("render is removed.").await;
    assert!(
        card.contains(to_do) && card.contains("› Ana's phone"),
        "{card}"
    );
    assert_eq!(fixture.daemon.asked(), [(gone.to_string(), Value::Null)]);
}

#[tokio::test]
async fn access_is_turned_off_for_all_and_a_problem_is_said() {
    let mut fixture = opened(access(true), two()).await;
    let mut stuck = access(false);
    stuck["problem"] = json!({ "error": "tailscale_failed", "message": "Tailscale failed." });
    list(&fixture.daemon, stuck, two());
    fixture.type_in("o");
    let card = fixture.until("Phone access: off").await;
    assert!(card.contains("Tailscale failed."), "{card}");
    // Once more, to give the port back.
    list(&fixture.daemon, access(false), two());
    fixture.type_in("o");
    let card = fixture.until("Turn it on with /connect.").await;
    assert!(card.contains("Work laptop"), "the devices stay: {card}");
    fixture.type_in("o");
    let off = (TURN_OFF.to_string(), json!({ "on": false }));
    assert_eq!(fixture.daemon.asked(), [off.clone(), off]);
}

#[tokio::test]
async fn an_empty_list_asks_for_a_key_again_that_came_too_early() {
    let mut fixture = opened(access(true), json!([])).await;
    let card = fixture.card();
    assert!(
        card.contains("o turn phone access off · esc close"),
        "{card}"
    );
    fixture.press_after(Duration::ZERO, KeyCode::Char('o'));
    let card = fixture.card();
    assert!(
        card.contains("One moment, then press the key again."),
        "{card}"
    );
    assert!(fixture.daemon.asked().is_empty());

    let mut fixture = opened(access(false), json!([])).await;
    fixture.press_after(Duration::ZERO, KeyCode::Char('o'));
    let card = fixture.card();
    assert!(card.contains("esc close"), "no key does anything: {card}");
}

#[tokio::test]
async fn a_device_that_is_gone_meanwhile_closes_what_is_asked_about_it() {
    let mut fixture = opened(access(true), two()).await;
    fixture.type_in("\nr");
    let laptop = json!([device("d2", "Work laptop", false, 60)]);
    list(&fixture.daemon, access(true), laptop);
    fixture.announce();
    fixture.until("› Work laptop").await;
    fixture.type_in("y");
    assert!(fixture.daemon.asked().is_empty());
}

#[tokio::test]
async fn an_old_daemon_and_an_empty_list_say_what_to_do() {
    let mut fixture = opened(access(true), json!([])).await;
    let card = fixture.card();
    assert!(card.contains("Connect one with /connect."), "{card}");

    let mut fixture = Fixture::new().await;
    fixture.app.client = DaemonClient::new("http://192.0.2.1:4780").unwrap();
    fixture.app.dispatch(Action::Devices(DevicesAction::Open));
    fixture
        .until("Run this command on the computer Ocean runs on.")
        .await;
}

#[tokio::test]
async fn a_long_list_follows_the_selected_device() {
    let many = (0..32).map(|n| device(&format!("d{n}"), &format!("Phone {n:02}"), true, 0));
    let many: Vec<_> = many.collect();
    let mut fixture = opened(access(true), json!(many)).await;
    let first = render_app_to_string(&mut fixture.app, 80, 24);
    assert!(first.contains("Phone 00") && !first.contains("Phone 31"));
    for _ in 0..40 {
        fixture.press(KeyCode::Down);
    }
    for (width, height) in [(80, 24), (44, 14)] {
        let last = render_app_to_string(&mut fixture.app, width, height);
        assert!(last.contains("› Phone 31"), "{last}");
        assert!(last.contains("Phone access: on."), "{last}");
    }
}
