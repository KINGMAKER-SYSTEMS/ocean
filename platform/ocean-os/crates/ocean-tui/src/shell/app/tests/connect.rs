use super::*;
use crate::shell::app::connect::ConnectAction;
use ocean_core::{DeviceChangeKind, EventEnvelope, OceanEvent};
use ratatui::{backend::TestBackend, style::Color, Terminal};
use serde_json::{json, Value};
use std::sync::Mutex;

const ANA: &str = "ana@example.com";
const ADDRESS: &str = "studio.example.ts.net";
const DEVICE: &str = "00000000-0000-0000-0000-000000000009";
const DECISION: &str = "POST /v1/devices/00000000-0000-0000-0000-000000000009/decision";
const LOOK: &str = "GET /v1/devices/access";
const TURN_ON: &str = "POST /v1/devices/access";
const CODE: &str = "POST /v1/devices/codes";
const CANCEL: &str = "DELETE /v1/devices/codes";

#[derive(Default)]
struct Told {
    answers: HashMap<String, (u16, Value)>,
    asked: Vec<(String, Value)>,
}

/// A daemon that gives the same answer to a request until the test changes it.
/// It accepts nothing without the owner's key.
#[derive(Clone)]
pub(super) struct Daemon(Arc<Mutex<Told>>);

impl Daemon {
    pub(super) fn answers(&self, route: &str, answer: Value) {
        self.says(route, 200, answer);
    }

    fn says(&self, route: &str, status: u16, answer: Value) {
        let mut told = self.0.lock().unwrap();
        told.answers.insert(route.into(), (status, answer));
    }

    pub(super) fn refuses(&self, route: &str, code: &str, message: &str) {
        self.says(route, 409, json!({ "error": code, "message": message }));
    }

    /// What it was asked since the last time, without the plain questions.
    pub(super) fn asked(&self) -> Vec<(String, Value)> {
        let mut asked = std::mem::take(&mut self.0.lock().unwrap().asked);
        asked.retain(|(route, _)| !route.starts_with("GET "));
        asked
    }

    async fn serve(self, listener: tokio::net::TcpListener) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = Vec::new();
            let (head, body) = loop {
                let mut part = [0; 4096];
                let read = socket.read(&mut part).await.unwrap_or(0);
                assert!(read > 0, "a whole request");
                request.extend_from_slice(&part[..read]);
                let text = String::from_utf8_lossy(&request);
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .map_or(0, |length| length.parse().unwrap());
                if body.len() >= length {
                    break (head.to_string(), body.to_string());
                }
            };
            let route = head.split(" HTTP/").next().unwrap().to_string();
            let (status, answer) = {
                let mut told = self.0.lock().unwrap();
                let body = serde_json::from_str(&body).unwrap_or_default();
                told.asked.push((route.clone(), body));
                match told.answers.get(&route) {
                    _ if route != "GET /health" && !head.contains("x-ocean-operator: the-key") => {
                        (403, json!({ "error": "operator_credential_invalid" }))
                    }
                    Some((status, answer)) => (*status, answer.clone()),
                    None => (404, Value::Null),
                }
            };
            let answer = match answer {
                Value::Null => String::new(),
                answer => answer.to_string(),
            };
            let reply = format!(
                "HTTP/1.1 {status} \r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len()
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    }
}

pub(super) struct Fixture {
    pub(super) app: App,
    actions: mpsc::UnboundedReceiver<Action>,
    pub(super) daemon: Daemon,
    /// The size of the window.
    size: (u16, u16),
    _key: tempfile::TempDir,
}

pub(super) fn access(on: bool) -> Value {
    json!({ "ok": true, "on": on, "address": ADDRESS, "sign_in": ANA, "problem": null })
}

fn devices(waiting: Value, code_ends_at: Value) -> Value {
    json!({
        "ok": true, "access": access(true), "devices": [], "waiting": waiting,
        "code_ends_at": code_ends_at,
    })
}

fn waiting() -> Value {
    json!({ "id": DEVICE, "sign_in": ANA, "label": "iPhone" })
}

fn ends_in(minutes: i64) -> Value {
    json!(chrono::Utc::now() + chrono::TimeDelta::minutes(minutes))
}

impl Fixture {
    pub(super) async fn new() -> Self {
        let daemon = Daemon(Arc::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(daemon.clone().serve(listener));

        let key = tempfile::tempdir().unwrap();
        let file = key.path().join("operator.key");
        std::fs::write(&file, "the-key").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .unwrap();
        let mut app = offline_app();
        app.client = DaemonClient::new(&format!("http://{address}")).unwrap();
        app.client.owner_key = file;
        // Nobody answers at the address that a device would open.
        app.client.direct = reqwest::Client::builder()
            .no_proxy()
            .resolve(ADDRESS, "127.0.0.1:1".parse().unwrap())
            .build()
            .unwrap();
        let (tx, actions) = mpsc::unbounded_channel();
        app.actions_tx = tx;
        app.session_id = Some(AgentSessionId(uuid::Uuid::from_u128(5)));
        let health = json!({
            "ok": true, "service": "ocean", "version": "1", "backend": "native", "web_app": true,
        });
        daemon.answers("GET /health", health);
        daemon.answers(LOOK, access(false));
        daemon.answers(TURN_ON, access(true));
        daemon.answers(CANCEL, json!({ "ok": true }));
        daemon.answers("GET /v1/devices", devices(Value::Null, Value::Null));
        Self {
            app,
            actions,
            daemon,
            size: (100, 50),
            _key: key,
        }
    }

    /// `/connect` with a code on the screen that ends in ten minutes.
    async fn with_code() -> Self {
        let mut fixture = Self::new().await;
        fixture.daemon.answers(LOOK, access(true));
        fixture.makes_codes();
        fixture.open();
        fixture.until("K7QF-2MXD").await;
        fixture.daemon.asked();
        fixture
    }

    /// The same, and a device waits.
    async fn with_device() -> Self {
        let mut fixture = Self::with_code().await;
        fixture.device_asks();
        fixture.until("Type the number on its screen: __").await;
        fixture
    }

    fn open(&mut self) {
        self.app.dispatch(Action::Connect(ConnectAction::Open));
    }

    /// Each code is a new one, as the daemon's are.
    fn makes_codes(&self) -> Value {
        let ends_at = ends_in(10);
        let code = json!({ "ok": true, "code": "K7QF-2MXD", "ends_at": ends_at });
        self.daemon.answers(CODE, code);
        let open = devices(Value::Null, ends_at.clone());
        self.daemon.answers("GET /v1/devices", open);
        ends_at
    }

    fn device_asks(&mut self) {
        let mut now = self.daemon.0.lock().unwrap().answers["GET /v1/devices"]
            .1
            .clone();
        now["waiting"] = waiting();
        self.daemon.answers("GET /v1/devices", now);
        self.announce();
    }

    pub(super) fn announce(&mut self) {
        let event = EventEnvelope::new(OceanEvent::DeviceChange {
            what: DeviceChangeKind::Waiting,
            name: "iPhone".into(),
            sign_in: ANA.into(),
        });
        self.app.dispatch(Action::OceanEvent(Box::new(event)));
    }

    /// The words on the card, whatever line they are on.
    pub(super) fn card(&mut self) -> String {
        let mut terminal = Terminal::new(TestBackend::new(self.size.0, self.size.1)).unwrap();
        terminal
            .draw(|frame| {
                let connect = self.app.connect.as_mut();
                connect.into_iter().for_each(|view| view.draw(frame));
                let devices = self.app.devices.as_mut();
                devices.into_iter().for_each(|view| view.draw(frame));
                let logout = self.app.logout.as_mut();
                logout.into_iter().for_each(|view| view.draw(frame));
            })
            .unwrap();
        let cells = terminal.backend().buffer().content();
        let rows = cells.chunks(self.size.0.into());
        let rows = rows.map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>());
        let rows = rows.collect::<Vec<_>>().join("\n");
        let words = rows.split(|c: char| c.is_whitespace() || "│┌┐└┘─▀".contains(c));
        words
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Lets the daemon and the clock go on until the card says `text`.
    pub(super) async fn until(&mut self, text: &str) -> String {
        loop {
            let card = self.card();
            if card.contains(text) {
                return card;
            }
            self.app
                .on_tick(Instant::now(), chrono::DateTime::UNIX_EPOCH);
            let action = tokio::time::timeout(Duration::from_secs(20), self.actions.recv());
            let action = action.await.unwrap_or_else(|_| panic!("{text}: {card}"));
            let action = action.unwrap();
            if matches!(
                action,
                Action::Connect(_) | Action::Devices(_) | Action::Logout(_)
            ) {
                self.app.dispatch(action);
            }
        }
    }

    /// A key while the card is on the screen, right after the one before it.
    pub(super) fn at_once(&mut self, key: KeyCode) {
        self.card();
        press(&mut self.app, key);
    }

    /// A key from somebody who has read the card.
    pub(super) fn press(&mut self, key: KeyCode) {
        self.press_after(Duration::from_secs(1), key);
    }

    pub(super) fn press_after(&mut self, rest: Duration, key: KeyCode) {
        let long_ago = Instant::now().checked_sub(rest);
        self.app.attentions().for_each(|card| {
            card.resting_since = card.resting_since.and(long_ago);
        });
        self.at_once(key);
    }

    pub(super) fn type_in(&mut self, keys: &str) {
        for key in keys.chars() {
            self.press(match key {
                '\n' => KeyCode::Enter,
                '\x08' => KeyCode::Backspace,
                key => KeyCode::Char(key),
            });
        }
    }
}

fn press(app: &mut App, code: KeyCode) {
    let key = crossterm::event::KeyEvent::new(code, KeyModifiers::NONE);
    app.on_crossterm(CrosstermEvent::Key(key));
}

#[tokio::test]
async fn a_phone_is_connected_step_by_step() {
    let mut fixture = Fixture::new().await;
    fixture.open();
    assert!(fixture.card().contains("Looking at Tailscale"));
    let card = fixture.until("Turn phone access on?").await;
    for text in [
        "The computer's name, studio.example.ts.net, will appear in a public list of certificates.",
        "signed in to it as ana@example.com",
        "y turn on",
    ] {
        assert!(card.contains(text), "{text}: {card}");
    }
    assert!(fixture.daemon.asked().is_empty(), "nothing has changed yet");

    let ends_at = fixture.makes_codes();
    fixture.type_in("y");
    fixture.until("K7QF-2MXD").await;
    // A key that is not one of this card's changes nothing.
    fixture.type_in("y");
    let card = fixture.card();
    assert!(card.contains("esc cancel"), "{card}");
    for text in [
        "sign in there as ana@example.com",
        "scan this with the camera",
        "https://studio.example.ts.net:4783/connect",
        "10 minutes left",
        "The first visit can take a minute.",
    ] {
        assert!(card.contains(text), "{text}: {card}");
    }
    let chat = uuid::Uuid::from_u128(5);
    assert_eq!(
        fixture.daemon.asked(),
        [
            (TURN_ON.to_string(), json!({ "on": true })),
            (CODE.to_string(), json!({ "open": chat })),
        ]
    );

    fixture.device_asks();
    let card = fixture.until("Type the number on its screen: __").await;
    assert!(card.contains("iPhone, signed in as ana@example.com, wants to connect."));
    // Enter counts only after two digits, and there are no more than two.
    fixture.type_in("4\n");
    assert!(fixture.card().contains("4_"));
    fixture.type_in("x\x0837\x082\n");
    let card = fixture.card();
    assert!(card.contains("1 Read, approve and send Sending means it can run any command on"));
    assert!(card.contains("2 Read and approve only"), "{card}");

    fixture.type_in("1");
    assert!(fixture.card().contains("Its name in your list: iPhone_"));
    assert!(fixture.daemon.asked().is_empty(), "nothing is said yet");
    let device = json!({
        "id": DEVICE, "name": "Ana's iPhone", "send": true, "sign_in": ANA,
        "last_seen_at": ends_at, "ends_at": ends_at,
    });
    let connected = json!({ "ok": true, "device": device });
    fixture.daemon.answers(DECISION, connected);
    for key in "\x08\x08\x08\x08\x08\x08Ana's iPhone\n\n".chars() {
        fixture.type_in(&key.to_string());
    }
    let card = fixture.until("Ana's iPhone is connected.").await;
    assert!(card.contains("See or remove it with /devices."), "{card}");
    // Sent once, and with the digits that were typed.
    assert_eq!(
        fixture.daemon.asked(),
        [(
            DECISION.to_string(),
            json!({ "number": 32, "send": true, "name": "Ana's iPhone" })
        )]
    );
    fixture.type_in("\n");
    assert!(fixture.app.connect.is_none());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(fixture.daemon.asked().is_empty(), "nothing is left to end");
}

const PASTE: &str =
    "curl -fsSL https://studio.example.ts.net:4783/connect/machine | sh -s K7QF-2MXD";

impl Fixture {
    /// How the daemon sees the machine that got its yes.
    fn machine_is(&mut self, state: &str, message: Value, code_ends_at: &Value) {
        let mut now = devices(Value::Null, code_ends_at.clone());
        now["joining"] = json!({
            "id": DEVICE, "name": "render", "state": state, "message": message,
        });
        self.daemon.answers("GET /v1/devices", now);
        self.announce();
    }

    /// A machine that waits for its number, after `m`.
    async fn with_machine() -> (Self, Value) {
        let mut fixture = Self::with_code().await;
        let ends_at = fixture.makes_codes();
        fixture.type_in("m");
        fixture.until(PASTE).await;
        assert_eq!(
            fixture.daemon.asked(),
            [
                (TURN_ON.to_string(), json!({ "on": true })),
                (CODE.to_string(), json!({ "machine": true })),
            ]
        );
        let mut asks = waiting();
        asks["label"] = "box.example.ts.net".into();
        asks["sign_in"] = "tag:server".into();
        asks["machine"] = json!({ "name": "box", "user": "gardener", "port": 22 });
        let now = devices(asks, ends_at.clone());
        fixture.daemon.answers("GET /v1/devices", now);
        fixture.announce();
        fixture.until("Type the number on its screen: __").await;
        (fixture, ends_at)
    }
}

#[tokio::test]
async fn a_machine_is_connected_in_the_same_places() {
    let (mut fixture, ends_at) = Fixture::with_machine().await;
    let card = fixture.card();
    for text in [
        "CONNECT A MACHINE",
        "box.example.ts.net, signed in as tag:server, wants to connect.",
        "Ocean will use the account gardener there.",
    ] {
        assert!(card.contains(text), "{text}: {card}");
    }
    // It gets a name and nobody asks what it may do.
    fixture.type_in("42\n");
    let card = fixture.card();
    assert!(card.contains("Ocean may ask it for: status."), "{card}");
    assert!(card.contains("Its name in your list: box_"), "{card}");
    let taken = "Ocean cannot use this name.";
    fixture.daemon.refuses(DECISION, "name_not_usable", taken);
    fixture.type_in("\n");
    fixture.until(taken).await;
    fixture.daemon.asked();
    fixture.daemon.answers(DECISION, json!({ "ok": true }));
    fixture.machine_is("adding", Value::Null, &ends_at);
    for key in "\x08\x08\x08render\n".chars() {
        fixture.type_in(&key.to_string());
    }
    let card = fixture.until("Now go back to render.").await;
    assert!(card.contains("asks y or n. esc cancel"), "{card}");
    let yes = json!({ "number": 42, "name": "render" });
    assert_eq!(fixture.daemon.asked(), [(DECISION.to_string(), yes)]);
    fixture.machine_is("checking", Value::Null, &ends_at);
    fixture.until("Ocean tries render…").await;
    fixture.machine_is("connected", Value::Null, &Value::Null);
    let card = fixture
        .until("render is connected. Ocean may ask for: status.")
        .await;
    assert!(card.contains("See or remove it with /devices."), "{card}");
    fixture.type_in("\n");
    assert!(fixture.app.connect.is_none());
}

#[tokio::test]
async fn a_machine_that_was_not_connected_says_why_and_esc_stops_one() {
    let why = "Turn it off for this machine, or use another port.";
    let (mut fixture, ends_at) = Fixture::with_machine().await;
    fixture.daemon.answers(DECISION, json!({ "ok": true }));
    fixture.machine_is("adding", Value::Null, &ends_at);
    fixture.until("Type the number").await;
    fixture.type_in("42\n\n");
    fixture.until("Now go back to box.").await;
    fixture.machine_is("failed", json!(why), &Value::Null);
    fixture.until(why).await;
    // Enter goes on with a machine.
    fixture.makes_codes();
    fixture.type_in("\n");
    fixture.until(PASTE).await;

    // A window that opens now takes over, and Esc ends the machine's request.
    let mut fixture = Fixture::new().await;
    fixture.machine_is("adding", Value::Null, &ends_at);
    fixture.open();
    fixture.until("Now go back to render.").await;
    assert!(fixture.daemon.asked().is_empty());
    fixture.press(KeyCode::Esc);
    let mut asked = Vec::new();
    while asked.is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
        asked = fixture.daemon.asked();
    }
    assert_eq!(asked, [(CANCEL.to_string(), json!({ "ends_at": ends_at }))]);
}

#[tokio::test]
async fn a_phone_that_asks_a_window_for_machines_is_asked_about_as_a_phone() {
    let (mut fixture, _) = Fixture::with_machine().await;
    // Another window makes a code for a phone, and the phone uses it.
    let now = devices(waiting(), ends_in(10));
    fixture.daemon.answers("GET /v1/devices", now);
    fixture.announce();
    fixture.until("This code no longer counts.").await;
    fixture.type_in("\n");
    let card = fixture.until("iPhone, signed in as").await;
    assert!(card.contains("CONNECT A PHONE OR LAPTOP"), "{card}");
    fixture.type_in("42\n");
    let card = fixture.card();
    assert!(card.contains("What may iPhone do?"), "{card}");
    fixture.type_in("2");
    let device = json!({
        "id": DEVICE, "name": "iPhone", "send": false, "sign_in": ANA,
        "last_seen_at": ends_in(0), "ends_at": ends_in(9),
    });
    let connected = json!({ "ok": true, "device": device });
    fixture.daemon.answers(DECISION, connected);
    fixture.daemon.asked();
    fixture.type_in("\n");
    fixture.until("iPhone is connected.").await;
    let yes = json!({ "number": 42, "send": false, "name": "iPhone" });
    assert_eq!(fixture.daemon.asked(), [(DECISION.to_string(), yes)]);
}

#[tokio::test]
async fn a_machine_needs_no_web_app_and_an_old_ocean_says_so() {
    let mut fixture = Fixture::new().await;
    let health = json!({
        "ok": true, "service": "ocean", "version": "1", "backend": "native", "web_app": false,
    });
    fixture.daemon.answers("GET /health", health);
    let mut without = access(true);
    without["web_app"] = false.into();
    fixture.daemon.answers(TURN_ON, without);
    fixture.open();
    fixture.until("m connect a machine").await;
    fixture.makes_codes();
    fixture.type_in("m");
    fixture.until("Turn phone access on?").await;
    fixture.type_in("y");
    fixture.until(PASTE).await;

    let mut fixture = Fixture::with_code().await;
    let unknown = json!({ "ok": false, "error": "invalid_request" });
    fixture.daemon.says(CODE, 400, unknown);
    fixture.type_in("m");
    fixture.until("This Ocean is too old for that.").await;
}

#[tokio::test]
async fn only_a_computer_that_starts_ocean_by_itself_needs_no_hint() {
    for starts_by_itself in [false, true] {
        let mut fixture = Fixture::with_device().await;
        fixture.app.connect.as_mut().unwrap().starts_by_itself = starts_by_itself;
        let device = json!({
            "id": DEVICE, "name": "iPhone", "send": false, "sign_in": ANA,
            "last_seen_at": ends_in(0), "ends_at": ends_in(9),
        });
        fixture
            .daemon
            .answers(DECISION, json!({ "ok": true, "device": device }));
        fixture.type_in("42\n2\n");
        let card = fixture.until("iPhone is connected.").await;
        let hint = "After a restart of this computer, open Ocean once";
        assert_eq!(card.contains(hint), !starts_by_itself, "{card}");
        let sent = json!({ "number": 42, "send": false, "name": "iPhone" });
        assert_eq!(fixture.daemon.asked(), [(DECISION.to_string(), sent)]);
    }
}

/// The number is for the daemon to compare. Before somebody types it, the screen
/// could show it only if the daemon had told it.
#[tokio::test]
async fn the_screen_never_shows_a_number_that_was_not_typed() {
    let mut fixture = Fixture::with_code().await;
    let mut told = waiting();
    told["number"] = json!(73);
    let ends_at = ends_in(10);
    fixture
        .daemon
        .answers("GET /v1/devices", devices(told, ends_at));
    fixture.announce();
    // Another window's code: this one ends before the device is shown.
    fixture.until("This code no longer counts.").await;
    fixture.type_in("\n");
    let card = fixture.until("Type the number on its screen: __").await;
    assert!(!card.contains("73"), "{card}");
}

#[tokio::test]
async fn whatever_is_in_the_way_is_said_and_can_be_tried_again() {
    for (route, message) in [
        (LOOK, "Tailscale is not installed on this computer."),
        (LOOK, "Open Tailscale, sign in, then try again."),
        (LOOK, "Turn on MagicDNS and HTTPS Certificates."),
        (TURN_ON, "This account may not change Tailscale's settings."),
        (TURN_ON, "Another program on this computer uses port 4783."),
        (TURN_ON, "Tailscale did not do what Ocean asked."),
        (CODE, "Ocean cannot read its list of devices."),
    ] {
        let mut fixture = Fixture::new().await;
        fixture.makes_codes();
        fixture.daemon.refuses(route, "some_code", message);
        fixture.open();
        if route != LOOK {
            fixture.until("Turn phone access on?").await;
            fixture.type_in("y");
        }
        let card = fixture.until(message).await;
        assert!(card.contains("r try again"), "{card}");
        let works = Fixture::new().await;
        works.makes_codes();
        let answer = works.daemon.0.lock().unwrap().answers[route].1.clone();
        fixture.daemon.answers(route, answer);
        fixture.type_in("r");
        fixture.until("Turn phone access on?").await;
        fixture.type_in("y");
        fixture.until("K7QF-2MXD").await;
    }
}

#[tokio::test]
async fn some_oceans_cannot_connect_a_device_at_all() {
    let mut health = json!({ "ok": true, "service": "ocean", "version": "1", "backend": "native" });
    // One that knows devices, but is too old to say whether it has the app.
    let mut fixture = Fixture::new().await;
    fixture.daemon.answers("GET /health", health.clone());
    fixture.daemon.says(LOOK, 405, Value::Null);
    fixture.open();
    fixture.until("This Ocean is too old for that.").await;

    let mut fixture = Fixture::new().await;
    fixture.daemon.says("GET /v1/devices", 404, Value::Null);
    fixture.open();
    fixture.until("This Ocean is too old for that.").await;

    health["web_app"] = false.into();
    let mut fixture = Fixture::new().await;
    fixture.daemon.answers("GET /health", health);
    fixture.open();
    let card = fixture.until("This Ocean has no web app").await;
    assert!(card.ends_with("esc close"), "{card}");

    // The door could not load the app that `/health` saw.
    let mut fixture = Fixture::new().await;
    let mut without = access(true);
    without["web_app"] = false.into();
    fixture.daemon.answers(TURN_ON, without);
    fixture.open();
    fixture.until("Turn phone access on?").await;
    fixture.type_in("y");
    fixture.until("This Ocean has no web app").await;
    let turned_on = (TURN_ON.to_string(), json!({ "on": true }));
    assert_eq!(fixture.daemon.asked(), [turned_on], "no code");

    let mut fixture = Fixture::new().await;
    std::fs::write(&fixture.app.client.owner_key, "another-key").unwrap();
    fixture.open();
    fixture.until("did not accept the owner's key").await;

    let mut fixture = Fixture::new().await;
    let key = fixture.app.client.owner_key.clone();
    fixture.app.client = DaemonClient::new("http://studio.example.ts.net:4780").unwrap();
    fixture.app.client.owner_key = key;
    fixture.open();
    fixture
        .until("Run this command on the computer Ocean runs on.")
        .await;
    fixture.type_in("\n");
    assert!(fixture.app.connect.is_none());
}

#[tokio::test]
async fn saying_no_leaves_phone_access_off() {
    for key in [KeyCode::Char('n'), KeyCode::Esc] {
        let mut fixture = Fixture::new().await;
        fixture.open();
        fixture.until("Turn phone access on?").await;
        fixture.press(key);
        assert!(fixture.app.connect.is_none());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(fixture.daemon.asked().is_empty());
    }
}

/// What may end while the person looks at the code or types.
#[tokio::test]
async fn a_code_or_request_that_is_over_says_why() {
    let over = |now: Value, text| (now, text);
    let mut off = devices(Value::Null, Value::Null);
    off["access"]["on"] = false.into();
    let mut let_in = devices(Value::Null, Value::Null);
    let_in["devices"] = json!([{
        "id": DEVICE, "name": "iPhone", "send": true, "sign_in": ANA,
        "last_seen_at": ends_in(0), "ends_at": ends_in(9),
    }]);
    let replaced = "Another window has made a new one or has answered, or Ocean was restarted.";
    for (now, text) in [
        over(devices(Value::Null, Value::Null), replaced),
        over(devices(Value::Null, ends_in(10)), replaced),
        over(off, "Phone access is off now."),
        over(let_in, "Another window has let this device in."),
    ] {
        for typed in ["", "4", "42\n", "42\n1"] {
            let mut fixture = Fixture::with_device().await;
            fixture.type_in(typed);
            fixture.daemon.answers("GET /v1/devices", now.clone());
            fixture.announce();
            let card = fixture.until("Press Enter for a new code.").await;
            assert!(card.contains(text), "{typed:?}: {card}");
            // The code is not this window's any more, so Esc does not end it.
            fixture.press(KeyCode::Esc);
            assert!(fixture.app.connect.is_none());
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(fixture.daemon.asked().is_empty());
        }
    }
}

#[tokio::test]
async fn a_code_ends_after_its_minutes_and_enter_makes_a_new_one() {
    let mut fixture = Fixture::new().await;
    fixture.daemon.answers(LOOK, access(true));
    let past = ends_in(-1);
    let code = json!({ "ok": true, "code": "OLDC-ODEX", "ends_at": past });
    fixture.daemon.answers(CODE, code);
    fixture.open();
    let card = fixture
        .until("The ten minutes of this code are over.")
        .await;
    assert!(!card.contains("OLDC-ODEX"), "{card}");
    fixture.makes_codes();
    fixture.type_in("\n");
    fixture.until("K7QF-2MXD").await;
}

#[tokio::test]
async fn a_wrong_number_ends_the_request() {
    let mut fixture = Fixture::with_device().await;
    let closed = "That was not the number, so the request is closed.";
    fixture.daemon.refuses(DECISION, "wrong_number", closed);
    fixture.type_in("42\n2\n");
    let card = fixture.until("Press Enter for a new code.").await;
    assert!(card.contains(closed), "{card}");
    fixture.makes_codes();
    fixture.type_in("\n");
    fixture.until("K7QF-2MXD").await;
}

#[tokio::test]
async fn a_yes_that_was_not_saved_can_be_said_again() {
    let mut fixture = Fixture::with_device().await;
    let full = "Ocean connects at most 32 devices. Remove one first.";
    fixture.daemon.refuses(DECISION, "too_many_devices", full);
    fixture.type_in("42\n2\n");
    let card = fixture.until(full).await;
    assert!(card.contains("Its name in your list: iPhone_"), "{card}");
    fixture.daemon.asked();
    fixture.type_in("\n");
    fixture.until("Connecting…").await;
    fixture.until(full).await;
    assert_eq!(fixture.daemon.asked().len(), 1);
}

#[tokio::test]
async fn no_and_esc_keep_the_device_out() {
    let mut fixture = Fixture::with_device().await;
    fixture.daemon.answers(DECISION, json!({ "ok": true }));
    fixture.type_in("42\nn");
    fixture.until("The device was not let in.").await;
    let no = json!({ "refuse": true });
    assert_eq!(fixture.daemon.asked(), [(DECISION.to_string(), no)]);

    for typed in ["", "42\n", "42\n1"] {
        let mut fixture = Fixture::with_device().await;
        fixture.type_in(typed);
        // Another window makes a code, and this one does not know it yet.
        let shown = fixture.daemon.0.lock().unwrap().answers[CODE].1.clone();
        fixture.makes_codes();
        fixture.press(KeyCode::Esc);
        assert!(fixture.app.connect.is_none());
        let cancelled = async {
            loop {
                let asked = fixture.daemon.asked();
                if !asked.is_empty() {
                    return asked;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let asked = tokio::time::timeout(Duration::from_secs(20), cancelled).await;
        let own = json!({ "ends_at": shown["ends_at"] });
        let expected = [(CANCEL.to_string(), own)];
        assert_eq!(asked.expect("the code is ended"), expected, "{typed:?}");
    }
}

#[tokio::test]
async fn a_device_that_waits_already_is_asked_about_at_once() {
    let mut fixture = Fixture::new().await;
    fixture
        .daemon
        .answers("GET /v1/devices", devices(waiting(), ends_in(5)));
    fixture.open();
    fixture.until("Type the number on its screen: __").await;
    assert!(fixture.daemon.asked().is_empty(), "no new code");
}

#[tokio::test]
async fn a_lost_daemon_is_said_until_it_answers() {
    let mut fixture = Fixture::with_code().await;
    let now = fixture.daemon.0.lock().unwrap().answers["GET /v1/devices"].clone();
    let not_now = json!({ "error": "busy", "message": "Ocean is restarting." });
    fixture.daemon.says("GET /v1/devices", 503, not_now);
    let card = fixture.until("Ocean is restarting.").await;
    assert!(card.contains("K7QF-2MXD"), "{card}");
    fixture.daemon.says("GET /v1/devices", now.0, now.1);
    fixture.announce();
    while fixture.card().contains("Ocean is restarting.") {
        fixture.until("K7QF-2MXD").await;
        fixture
            .app
            .on_tick(Instant::now(), chrono::DateTime::UNIX_EPOCH);
        let action = fixture.actions.recv().await.unwrap();
        fixture.app.dispatch(action);
    }
}

// ── A yes that nobody meant ──────────────────────────────────────────────

#[tokio::test]
async fn pasted_text_is_not_the_number() {
    let mut fixture = Fixture::with_device().await;
    fixture
        .app
        .on_crossterm(CrosstermEvent::Paste("42\n1\n".into()));
    let card = fixture.card();
    assert!(card.contains("Type the number on its screen: __"), "{card}");
    assert!(card.contains("Pasted text does not count."), "{card}");

    // Some terminals send a paste as keys, one right after the other.
    fixture.press(KeyCode::Char('4'));
    for key in ['2', '\n', '1', '\n', '\n'] {
        fixture.at_once(match key {
            '\n' => KeyCode::Enter,
            key => KeyCode::Char(key),
        });
    }
    assert!(fixture.card().contains("What may iPhone do?"));
    assert!(fixture.daemon.asked().is_empty());
}

#[tokio::test]
async fn a_held_key_and_keys_for_the_chat_say_nothing() {
    // Typing goes on although a card came up.
    let mut fixture = Fixture::new().await;
    fixture.open();
    fixture.until("Turn phone access on?").await;
    for key in "yes, please, and yes".chars() {
        fixture.at_once(KeyCode::Char(key));
    }
    assert!(fixture.card().contains("Turn phone access on?"));
    assert!(fixture.daemon.asked().is_empty());
    assert!(fixture.app.chat.composer_text().is_empty());

    // A held key, with and without a terminal that tells it from single ones.
    let mut fixture = Fixture::with_device().await;
    fixture.press(KeyCode::Char('1'));
    let mut held = crossterm::event::KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE);
    held.kind = KeyEventKind::Repeat;
    fixture.app.on_crossterm(CrosstermEvent::Key(held));
    assert!(fixture.card().contains("its screen: 1_"));
    for _ in 0..5 {
        fixture.at_once(KeyCode::Char('1'));
    }
    assert!(fixture.card().contains("its screen: 11"));
    let chord = crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL);
    fixture.app.on_crossterm(CrosstermEvent::Key(chord));
    assert!(fixture.card().contains("its screen: 11"));
    for _ in 0..5 {
        fixture.at_once(KeyCode::Enter);
    }
    assert!(fixture.card().contains("What may iPhone do?"));
    assert!(fixture.daemon.asked().is_empty());
}

#[tokio::test]
async fn nobody_agrees_to_what_the_window_cannot_show() {
    let mut fixture = Fixture::new().await;
    fixture.open();
    fixture.until("Turn phone access on?").await;
    fixture.size = (40, 8);
    let card = fixture.card();
    assert!(card.contains("Make this window larger."), "{card}");
    fixture.type_in("y");
    assert!(fixture.daemon.asked().is_empty());

    fixture.size = (100, 50);
    fixture.card();
    // So small that the workbench draws nothing at all.
    render_app_to_string(&mut fixture.app, 30, 5);
    let long_ago = Instant::now().checked_sub(Duration::from_secs(1));
    let view = fixture.app.connect.as_mut().unwrap();
    view.attention.resting_since = long_ago;
    press(&mut fixture.app, KeyCode::Char('y'));
    assert!(fixture.daemon.asked().is_empty());
    fixture.type_in("y");
    assert!(fixture.card().contains("Getting ready"));
}

// ── The code on the screen ───────────────────────────────────────────────

/// The QR code on a frame, as rows of dark modules inside its white edge.
fn qr_on(app: &mut App, width: u16, height: u16) -> Option<Vec<Vec<bool>>> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    let buffer = terminal.backend().buffer().clone();
    let is_module = |color| matches!(color, Color::Indexed(16 | 231));
    let mut rows = Vec::new();
    for y in 0..height {
        let cells = (0..width).filter_map(|x| buffer.cell((x, y)));
        let cells = cells.filter(|cell| cell.symbol() == "▀" && is_module(cell.fg));
        let cells: Vec<_> = cells.collect();
        if !cells.is_empty() {
            let dark = |color| color == Color::Indexed(16);
            rows.push(cells.iter().map(|cell| dark(cell.fg)).collect::<Vec<_>>());
            rows.push(cells.iter().map(|cell| dark(cell.bg)).collect());
        }
    }
    (!rows.is_empty()).then_some(rows)
}

#[tokio::test]
async fn the_qr_code_is_whole_or_not_there() {
    let mut fixture = Fixture::with_code().await;
    let link = "https://studio.example.ts.net:4783/connect#K7QF-2MXD";
    let expected = qrcode::QrCode::with_error_correction_level(link, qrcode::EcLevel::L).unwrap();
    let size = expected.width();
    let mut seen = 0;
    for (width, height) in [
        (80, 50),
        (80, 24),
        (100, 30),
        (60, 50),
        (44, 60),
        (40, 60),
        (40, 8),
        (200, 60),
    ] {
        fixture.size = (width, height);
        let screen = fixture.card();
        let about = format!("{width}x{height}: {screen}");
        assert!(screen.contains("K7QF-2MXD"), "{about}");
        if width >= 60 {
            assert!(
                screen.contains("https://studio.example.ts.net:4783/connect"),
                "{about}"
            );
        }
        let Some(rows) = qr_on(&mut fixture.app, width, height) else {
            assert!((width, height) != (80, 50), "{about}");
            assert!(
                height < 24 || screen.contains("to see the QR code"),
                "{about}"
            );
            continue;
        };
        seen += 1;
        // Four modules of white on each side, and one more below where the code has
        // an odd number of rows.
        assert_eq!(rows.len(), (size + 9) / 2 * 2, "{about}");
        for (y, row) in rows.iter().enumerate() {
            assert_eq!(row.len(), size + 8, "{about}");
            for (x, dark) in row.iter().enumerate() {
                let inside = (4..size + 4).contains(&x) && (4..size + 4).contains(&y);
                let expected = inside && expected[(x - 4, y - 4)] == qrcode::Color::Dark;
                assert_eq!(*dark, expected, "module {x},{y} in {about}");
            }
        }
    }
    assert!(seen >= 3);
}

#[tokio::test]
async fn beam_connects_a_device_unless_a_web_surface_is_published() {
    let mut app = offline_app();
    assert!(matches!(
        app.beam(None),
        Some(Action::Connect(ConnectAction::Open))
    ));

    let surface = || Some("https://ocean.example.com".to_string());
    assert!(app.beam(surface()).is_none());
    assert_eq!(app.status, "no session yet — send a message first");
}
