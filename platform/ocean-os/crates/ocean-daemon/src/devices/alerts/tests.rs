use std::sync::{Arc, Mutex};

use ocean_core::{PermissionId, PermissionStatus, RequestId, SessionId};
use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_FIXED};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    time::sleep,
};
use uuid::Uuid;

use super::*;
use crate::{
    bus::EventBus,
    devices::{
        door::tests::Ocean,
        tests::{app_of, daemon, join, send, Log},
    },
    request_control::PermissionWaiter,
    scripted_model::{with_model, PROMPT},
};

const PHONE: &str = "https://web.push.apple.com/QOXuS-phone";
const TABLET: &str = "https://fcm.googleapis.com/fcm/send/d7:tablet";
const ALERTS: &str = "/v1/devices/self/alerts";

/// Push services that only remember.
#[derive(Clone)]
struct Fake(Arc<Mutex<Services>>);

struct Services {
    answer: Option<StatusCode>,
    alerts: Vec<(Instant, Request)>,
}

#[async_trait]
impl Push for Fake {
    async fn send(&self, alert: Request) -> Option<StatusCode> {
        let mut services = self.0.lock().unwrap();
        services.alerts.push((Instant::now(), alert));
        services.answer
    }
}

impl Fake {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Services {
            answer: Some(StatusCode::CREATED),
            alerts: Vec::new(),
        })))
    }

    /// Devices whose alerts go here.
    fn devices(&self, folder: &TempDir) -> Arc<Devices> {
        Arc::new(Devices {
            push: Box::new(self.clone()),
            ..Devices::new(folder.path(), EventBus::new(16))
        })
    }

    fn answers(&self, status: u16) {
        self.0.lock().unwrap().answer = StatusCode::from_u16(status).ok();
    }

    /// Where the alerts went since the last time, and how many seconds after `from`.
    fn sent(&self, from: Instant) -> Vec<(u64, String)> {
        let alerts = std::mem::take(&mut self.0.lock().unwrap().alerts);
        let shown = |(at, alert): (Instant, Request)| {
            (
                at.duration_since(from).as_secs_f32().round() as u64,
                alert.url().to_string(),
            )
        };
        alerts.into_iter().map(shown).collect()
    }
}

/// An Ocean whose alerts are watched, on a clock that a test moves by sleeping.
struct Watched {
    state: AppState,
    services: Fake,
    from: Instant,
    folder: TempDir,
}

impl Watched {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let (mut state, _) = daemon(&folder);
        let services = Fake::new();
        state.devices = services.devices(&folder);
        tokio::spawn(watch(state.clone()));
        Self {
            state,
            services,
            from: Instant::now(),
            folder,
        }
    }

    /// A device with alerts on.
    fn device(&self, name: &str, endpoint: &str) -> String {
        let (device, _) = join(&self.state.devices, name, false);
        let list = &self.state.devices.list;
        list.set_alerts(&device.id, Some(endpoint.into()), Utc::now())
            .unwrap();
        device.id
    }

    /// A tool that waits for a yes.
    async fn ask(&self) -> PermissionId {
        let (id, turn) = (PermissionId::new_v4(), RequestId::new_v4());
        let asked = PermissionWaiter {
            status: PermissionStatus {
                permission_id: id,
                request_id: turn,
                session_id: None,
                tool: "bash".into(),
                reason: String::new(),
                args: json!({ "command": "a secret" }),
                created_at: Utc::now(),
                person_required: false,
                can_always_allow: false,
                room: None,
            },
            sender: None,
            decision_token: None,
            always_allowed: None,
        };
        self.state.permissions.write().await.insert(id, asked);
        let turn = self.state.runtime.turn_notices(turn, SessionId::new_v4());
        drop(turn.ask_permission());
        id
    }

    async fn answer(&self, question: PermissionId) {
        self.state.permissions.write().await.remove(&question);
    }

    async fn wait(&self, seconds: u64) {
        sleep(Duration::from_secs(seconds)).await;
    }

    fn sent(&self) -> Vec<(u64, String)> {
        self.services.sent(self.from)
    }
}

fn to(endpoint: &str, at: &[u64]) -> Vec<(u64, String)> {
    at.iter().map(|at| (*at, endpoint.to_string())).collect()
}

// ── When ─────────────────────────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn a_question_that_waits_ten_seconds_alerts_once() {
    let ocean = Watched::new();
    ocean.device("iPhone", PHONE);
    let question = ocean.ask().await;
    ocean.wait(9).await;
    assert_eq!(ocean.sent(), []);
    ocean.wait(2).await;
    assert_eq!(ocean.sent(), to(PHONE, &[10]));
    ocean.wait(3_600).await;
    assert_eq!(ocean.sent(), []);
    ocean.answer(question).await;

    let quick = ocean.ask().await;
    ocean.wait(8).await;
    ocean.answer(quick).await;
    ocean.wait(3_600).await;
    assert_eq!(ocean.sent(), []);
}

#[tokio::test(start_paused = true)]
async fn many_questions_make_one_alert_a_minute() {
    let ocean = Watched::new();
    ocean.device("iPhone", PHONE);
    ocean.device("Pixel", TABLET);
    for _ in 0..5 {
        ocean.ask().await;
        ocean.wait(20).await;
    }
    ocean.wait(3_600).await;
    let mut sent = ocean.sent();
    sent.sort();
    // The first question, those of the minute after it, and the last one.
    let mut expected = [to(PHONE, &[10, 70, 130]), to(TABLET, &[10, 70, 130])].concat();
    expected.sort();
    assert_eq!(sent, expected);
}

#[tokio::test(start_paused = true)]
async fn nothing_is_sent_without_alerts_or_to_a_removed_device() {
    let ocean = Watched::new();
    let phone = ocean.device("iPhone", PHONE);
    ocean.device("Pixel", TABLET);
    join(&ocean.state.devices, "iPad", true);
    ocean.ask().await;
    ocean.wait(5).await;
    ocean.state.devices.remove(&phone).unwrap();
    ocean.wait(60).await;
    assert_eq!(ocean.sent(), to(TABLET, &[10]));
}

#[tokio::test(start_paused = true)]
async fn what_a_person_has_seen_alerts_nobody() {
    let ocean = Watched::new();
    ocean.device("iPhone", PHONE);
    ocean.ask().await;
    let ids = running::questions(&ocean.state).await.unwrap();
    let seen = json!({ "seen": ids }).to_string();
    let file = ocean.folder.path().join("needs-you-seen.json");
    std::fs::write(file, seen).unwrap();
    ocean.wait(60).await;
    assert_eq!(ocean.sent(), []);
}

/// A form or a choice waits for a person like a permission does.
#[tokio::test]
async fn a_form_that_waits_is_a_question() {
    let folder = tempfile::tempdir().unwrap();
    let (mut state, _) = daemon(&folder);
    with_model(&mut state, &[("component_wait", json!({ "id": "form" }))]);
    let turn = json!({ "prompt": PROMPT, "cwd": folder.path() });
    let (status, turn) = send(&app_of(&state), &[], "POST /v1/agent/turns", turn).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{turn}");
    let asked = async {
        while Rounds::default().look(&state).await.is_none() {
            sleep(Duration::from_millis(20)).await;
        }
    };
    let asked = tokio::time::timeout(Duration::from_secs(20), asked).await;
    asked.expect("the form is a question");
}

#[tokio::test(start_paused = true)]
async fn alerts_go_out_while_the_door_is_open() {
    let mut ocean = Ocean::new();
    let services = Fake::new();
    ocean.state.devices = services.devices(&ocean.folder);
    let watched = Watched {
        state: ocean.state.clone(),
        services,
        from: Instant::now(),
        folder: tempfile::tempdir().unwrap(),
    };
    watched.device("iPhone", PHONE);
    let door = &ocean.state.door;
    watched.ask().await;
    watched.wait(60).await;
    assert_eq!(watched.sent(), []);
    door.turn_on(&ocean.state).await.unwrap();
    watched.wait(60).await;
    assert_eq!(watched.sent().len(), 1);
    door.turn_off().await.unwrap();
    watched.ask().await;
    watched.wait(600).await;
    assert_eq!(watched.sent(), []);
}

// ── What the push service says ───────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn an_address_that_has_ended_is_forgotten() {
    for status in [404, 410] {
        let ocean = Watched::new();
        ocean.device("iPhone", PHONE);
        ocean.services.answers(status);
        ocean.ask().await;
        ocean.wait(60).await;
        assert_eq!(ocean.sent().len(), 1);
        assert_eq!(ocean.state.devices.with_alerts(), []);
        ocean.ask().await;
        ocean.wait(600).await;
        assert_eq!(ocean.sent(), []);
    }
}

#[tokio::test(start_paused = true)]
async fn a_busy_service_gets_one_more_try_while_the_question_waits() {
    for status in [429, 503] {
        let ocean = Watched::new();
        ocean.device("iPhone", PHONE);
        ocean.services.answers(status);
        let question = ocean.ask().await;
        ocean.wait(600).await;
        assert_eq!(ocean.sent(), to(PHONE, &[10, 70]));
        ocean.answer(question).await;

        let question = ocean.ask().await;
        ocean.wait(30).await;
        assert_eq!(ocean.sent().len(), 1);
        ocean.answer(question).await;
        // Another question starts anew, and its own alert is no second try.
        ocean.wait(25).await;
        ocean.ask().await;
        ocean.services.answers(201);
        ocean.wait(600).await;
        assert_eq!(ocean.sent().len(), 1);
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn what_stays_wrong_is_logged_once_an_hour_without_the_address() {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    // Alone, it could miss a line that a test on another thread logs first.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    let _capture = tracing::subscriber::set_default(subscriber);

    let ocean = Watched::new();
    ocean.device("iPhone", PHONE);
    for (status, text) in [
        (403, "check this computer's clock"),
        (0, "the push service cannot be reached"),
    ] {
        ocean.services.answers(status);
        for _ in 0..12 {
            let question = ocean.ask().await;
            ocean.wait(600).await;
            ocean.answer(question).await;
        }
        assert_eq!(ocean.sent().len(), 12);
        let log = log.text();
        assert_eq!(log.matches(text).count(), 2, "{log}");
    }
    let log = log.text();
    for private in ["push.apple.com", "QOXuS", "vapid", "a secret"] {
        assert!(!log.contains(private), "{private} in {log}");
    }
}

// ── What is sent ─────────────────────────────────────────────────────────

#[tokio::test]
async fn an_alert_says_who_sends_it_and_nothing_else() {
    let saved = Key::make();
    let key = Key::read(&saved).unwrap();
    let now = Utc::now();
    let mut alert = key.alert(endpoint(PHONE).unwrap(), now);
    assert_eq!(
        (alert.method(), alert.url().as_str()),
        (&Method::POST, PHONE)
    );
    assert!(alert.body().is_none());

    let sender = alert.headers()["authorization"].to_str().unwrap();
    let (token, public) = sender
        .strip_prefix("vapid t=")
        .and_then(|sender| sender.split_once(", k="))
        .unwrap();
    assert_eq!(public, key.public());
    let (signed, signature) = token.rsplit_once('.').unwrap();
    let bytes = |text: &str| URL_SAFE_NO_PAD.decode(text).unwrap();
    // As a browser wants it: 65 bytes, the point itself.
    assert_eq!((bytes(public).len(), bytes(public)[0]), (65, 4));
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, bytes(public))
        .verify(signed.as_bytes(), &bytes(signature))
        .expect("the push service can check the token");
    let json = |text: &str| -> Value { serde_json::from_slice(&bytes(text)).unwrap() };
    let (head, claims) = signed.split_once('.').unwrap();
    assert_eq!(json(head), json!({ "typ": "JWT", "alg": "ES256" }));
    assert_eq!(
        json(claims),
        json!({
            "aud": "https://web.push.apple.com",
            "exp": now.timestamp() + 12 * 60 * 60,
            "sub": "https://github.com/KINGMAKER-SYSTEMS/ocean",
        })
    );

    // The same request as it goes over the wire.
    let service = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = service.local_addr().unwrap();
    *alert.url_mut() = format!("http://{address}/QOXuS-phone").parse().unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let receive = async {
        let (mut connection, _) = service.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(connection.read_u8().await.unwrap());
        }
        let answer = b"HTTP/1.1 201 Created\r\ncontent-length: 0\r\n\r\n";
        connection.write_all(answer).await.unwrap();
        String::from_utf8(request).unwrap()
    };
    let (answer, request) = tokio::join!(client.execute(alert), receive);
    assert_eq!(answer.unwrap().status(), StatusCode::CREATED);
    let mut lines: Vec<_> = request
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with("authorization: vapid t="))
        .collect();
    lines[1..].sort_unstable();
    assert_eq!(
        lines,
        [
            "POST /QOXuS-phone HTTP/1.1",
            "accept: */*",
            "content-length: 0",
            &format!("host: {address}"),
            "topic: ocean-waiting",
            "ttl: 600",
            "urgency: high",
        ]
    );
}

#[test]
fn only_the_push_services_of_the_browsers_are_called() {
    for good in [
        PHONE,
        TABLET,
        "https://push.apple.com/a",
        "https://updates.push.services.mozilla.com/wpush/v2/gAAA_-",
        "https://wns2-par02p.notify.windows.com/w/?token=BQYA%2bab",
    ] {
        assert!(endpoint(good).is_some(), "{good}");
    }
    let long = format!("{PHONE}{}", "a".repeat(1_024 - PHONE.len()));
    assert!(endpoint(&long).is_some());
    for bad in [
        "http://web.push.apple.com/a",
        "https://203.0.113.7/a",
        "https://localhost/a",
        "https://127.0.0.1/a",
        "https://[::1]/a",
        "https://push.apple.com.evil.example/a",
        "https://evilpush.apple.com/a",
        "https://evil-notify.windows.com/a",
        "https://notify.windows.com.evil.example/a",
        "https://sub.fcm.googleapis.com/a",
        "https://fcm.googleapis.com.evil.example/a",
        "https://ana@push.apple.com/a",
        "https://push.apple.com@evil.example/a",
        "https://:x@push.apple.com/a",
        "https://push.apple.com:8443/a",
        "https://push.apple.com:443/a",
        "https://push.apple.com./a",
        "https://push.apple.com/a#b",
        "https://evil.example/a#push.apple.com",
        "https://evil.example\\.push.apple.com/a",
        " https://push.apple.com/a",
        "https:push.apple.com/a",
        "push.apple.com/a",
        "",
        &format!("{long}a"),
    ] {
        assert!(endpoint(bad).is_none(), "{bad}");
    }
}

// ── The key ──────────────────────────────────────────────────────────────

#[test]
fn the_key_is_made_once_and_never_replaced() {
    let folder = tempfile::tempdir().unwrap();
    let devices = || Devices::new(folder.path(), EventBus::new(16));
    let file = folder.path().join("devices/alert-key.pk8");
    assert!(!file.exists());
    let first = devices().alert_key().unwrap().public();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(devices().alert_key().unwrap().public(), first);

    std::fs::write(&file, "damaged").unwrap();
    let refused = devices().alert_key().err().unwrap();
    assert_eq!(refused.code(), "alert_key_unreadable");
    assert_eq!(std::fs::read(&file).unwrap(), b"damaged");
}

// ── The routes ───────────────────────────────────────────────────────────

#[tokio::test]
async fn a_device_turns_its_alerts_on_tests_them_and_turns_them_off() {
    let mut ocean = Ocean::new();
    let services = Fake::new();
    ocean.state.devices = services.devices(&ocean.folder);
    assert_eq!(ocean.access(true).await.0, StatusCode::OK);
    let (_, phone) = join(&ocean.state.devices, "iPhone", false);
    let (_, tablet) = join(&ocean.state.devices, "iPad", true);
    let mut told = Vec::new();
    let mut ask = async |secret: &str, method: &str, body: Value| {
        let route = format!("{} {ALERTS}{}", method.replace("TEST", "POST"), {
            if method == "TEST" {
                "/test"
            } else {
                ""
            }
        });
        let answer = ocean.send(&route, ocean.headers(secret), body).await;
        let status = answer.status().as_u16();
        let answer: Value = answer.json().await.unwrap();
        told.push(answer.to_string());
        (status, answer)
    };
    let key = ocean.state.devices.alert_key().unwrap().public();
    let shown = |on: bool| (200, json!({ "ok": true, "on": on, "key": key }));
    let done = (200, json!({ "ok": true }));
    let on = |endpoint: &str| json!({ "endpoint": endpoint });

    assert_eq!(ask(&phone, "GET", Value::Null).await, shown(false));
    let (status, answer) = ask(&phone, "TEST", Value::Null).await;
    assert_eq!((status, &answer["error"]), (409, &json!("alerts_off")));
    for bad in [on("https://127.0.0.1/a"), json!({}), json!([PHONE])] {
        assert_eq!(ask(&phone, "PUT", bad).await.0, 400);
    }
    assert_eq!(ask(&phone, "GET", Value::Null).await, shown(false));

    assert_eq!(ask(&phone, "PUT", on(PHONE)).await, done);
    assert_eq!(ask(&phone, "GET", Value::Null).await, shown(true));
    assert_eq!(ask(&tablet, "GET", Value::Null).await, shown(false));
    assert_eq!(ask(&phone, "TEST", Value::Null).await, done);
    let sent = services.sent(Instant::now()).into_iter();
    assert_eq!(sent.map(|(_, to)| to).collect::<Vec<_>>(), [PHONE]);
    let (status, answer) = ask(&phone, "TEST", Value::Null).await;
    assert_eq!((status, &answer["error"]), (409, &json!("just_tested")));
    assert_eq!(services.sent(Instant::now()), []);

    // Each start of the app sends it again, which writes nothing.
    let list = ocean.folder.path().join("devices/devices.json");
    let written = || std::fs::metadata(&list).unwrap().modified().unwrap();
    let before = written();
    assert_eq!(ask(&phone, "PUT", on(PHONE)).await, done);
    assert_eq!(written(), before);

    // One browser that joined twice gets one alert.
    assert_eq!(ask(&tablet, "PUT", on(PHONE)).await, done);
    assert_eq!(ocean.state.devices.with_alerts().len(), 1);
    assert_eq!(ask(&phone, "GET", Value::Null).await, shown(false));
    for (answer, code) in [
        (403, "alert_refused"),
        (503, "push_service_busy"),
        (0, "push_service_unreachable"),
        (410, "alerts_off"),
    ] {
        services.answers(answer);
        ocean.state.devices.live().tests.clear();
        let (status, answer) = ask(&tablet, "TEST", Value::Null).await;
        assert!(status >= 400, "{answer}");
        assert_eq!(answer["error"], code);
        assert!(answer["message"].is_string());
    }
    assert_eq!(ask(&tablet, "GET", Value::Null).await, shown(false));

    assert_eq!(ask(&phone, "PUT", on(PHONE)).await, done);
    let owner = ocean.owner("GET /v1/devices", Value::Null).await.1;
    assert_eq!(owner["devices"].as_array().unwrap().len(), 2);
    assert_eq!(ask(&phone, "DELETE", Value::Null).await, done);
    assert_eq!(ask(&phone, "GET", Value::Null).await, shown(false));
    // Not even a trace is left.
    assert!(!std::fs::read_to_string(&list).unwrap().contains("alerts"));

    std::fs::write(list.with_file_name("alert-key.pk8"), "damaged").unwrap();
    let (status, answer) = ask(&phone, "GET", Value::Null).await;
    assert_eq!(
        (status, &answer["error"]),
        (503, &json!("alert_key_unreadable"))
    );
    told.push(owner.to_string());
    for answer in told {
        assert!(!answer.contains("QOXuS"), "{answer}");
    }
    let nobody = Uuid::new_v4().to_string();
    let route = format!("GET {ALERTS}");
    let answer = ocean.ask(&route, ocean.headers(&nobody)).await;
    assert_eq!(answer.0, StatusCode::UNAUTHORIZED);
}
