use std::{net::Ipv4Addr, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    body::Body,
    http::{Request as HttpRequest, StatusCode},
    Router,
};
use chrono::TimeDelta;
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt as _;

use super::{joining::LIFETIME, *};
use crate::AppState;

pub(super) const ANA: &str = "ana@example.com";
const HERE: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
const THERE: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 2));

fn refusal<T>(result: Result<T, ApiError>) -> &'static str {
    result.err().expect("a refusal").code()
}

fn fixture() -> (TempDir, Devices) {
    let folder = tempfile::tempdir().unwrap();
    let devices = Devices::new(folder.path(), EventBus::new(16));
    (folder, devices)
}

fn file(folder: &TempDir) -> PathBuf {
    folder.path().join("devices/devices.json")
}

fn saved(folder: &TempDir) -> Value {
    serde_json::from_slice(&std::fs::read(file(folder)).unwrap()).unwrap()
}

/// A device that typed the right code and waits.
pub(super) fn knock(devices: &Devices) -> Knock {
    let (code, _) = devices.make_code(None).unwrap();
    devices.knock(&code, ANA, HERE, "iPhone").unwrap()
}

/// A device that is in, and its secret.
pub(super) fn join(devices: &Devices, name: &str, send: bool) -> (Device, String) {
    let knock = knock(devices);
    let device = devices
        .connect(&knock.id, knock.number, name, send)
        .unwrap();
    (device, knock.secret)
}

/// A waiting request, to give straight to a list, and its device's secret.
fn request() -> (Request, String) {
    let (mut joining, now) = (Joining::default(), Instant::now());
    let code = joining.start(None, now);
    let secret = joining
        .knock(&code, ANA, HERE, "iPhone", now)
        .unwrap()
        .secret;
    (joining.waiting(now).unwrap().clone(), secret)
}

// ── The code ─────────────────────────────────────────────────────────────

#[test]
fn a_code_is_easy_to_read_and_to_type() {
    let now = Instant::now();
    for _ in 0..200 {
        let mut joining = Joining::default();
        let code = joining.start(None, now);
        let (start, end) = code.split_once('-').unwrap();
        assert_eq!((start.len(), end.len()), (4, 4), "{code}");
        assert!(
            code.chars()
                .all(|c| matches!(c, 'A'..='Z' | '2'..='9' | '-') && !matches!(c, 'I' | 'O')),
            "{code}"
        );
        let typed = format!(" {} {}", start.to_lowercase(), end.to_lowercase());
        let knock = joining.knock(&typed, ANA, HERE, "iPhone", now).unwrap();
        assert!((10..=99).contains(&knock.number), "{}", knock.number);
    }
}

#[test]
fn five_wrong_codes_close_one_address_until_the_next_code() {
    let mut joining = Joining::default();
    let now = Instant::now();
    let code = joining.start(None, now);
    for _ in 0..5 {
        let wrong = joining.knock("K7QF-2MXD", ANA, HERE, "iPhone", now);
        assert_eq!(refusal(wrong), "wrong_code");
    }
    let right = joining.knock(&code, ANA, HERE, "iPhone", now);
    assert_eq!(refusal(right), "too_many_tries");
    assert!(joining.knock(&code, ANA, THERE, "iPhone", now).is_ok());

    let next = joining.start(None, now);
    assert!(joining.knock(&next, ANA, HERE, "iPhone", now).is_ok());
}

#[test]
fn wrong_codes_from_many_addresses_close_it_for_all() {
    let mut joining = Joining::default();
    let now = Instant::now();
    let code = joining.start(None, now);
    for last in 0..100 {
        let address = IpAddr::V4(Ipv4Addr::new(198, 51, 100, last));
        let wrong = joining.knock("wrong", ANA, address, "iPhone", now);
        assert_eq!(refusal(wrong), "wrong_code");
    }
    let right = joining.knock(&code, ANA, HERE, "iPhone", now);
    assert_eq!(refusal(right), "too_many_tries");
}

#[test]
fn a_code_works_once_and_for_ten_minutes() {
    let mut joining = Joining::default();
    let made = Instant::now();
    let almost = made + LIFETIME - Duration::from_secs(1);

    let code = joining.start(None, made);
    assert!(joining.knock(&code, ANA, HERE, "iPhone", almost).is_ok());
    let again = joining.knock(&code, ANA, HERE, "iPhone", almost);
    assert_eq!(refusal(again), "code_ended");

    let late = joining.start(None, made);
    let ended = joining.knock(&late, ANA, HERE, "iPhone", made + LIFETIME);
    assert_eq!(refusal(ended), "code_ended");
}

/// Two windows can each make a code. This is how one learns that its own is over.
#[test]
fn the_end_of_a_code_tells_whether_it_is_still_the_open_one() {
    let (_folder, devices) = fixture();
    let open = || devices.overview().unwrap().code_ends_at;
    assert_eq!(open(), None);
    let (_, first) = devices.make_code(None).unwrap();
    assert_eq!(open(), Some(first));
    let (code, second) = devices.make_code(None).unwrap();
    assert_ne!(first, second);
    let knock = devices.knock(&code, ANA, HERE, "iPhone").unwrap();
    assert_eq!(open(), Some(second), "a device waits");
    devices
        .connect(&knock.id, knock.number, "iPhone", false)
        .unwrap();
    assert_eq!(open(), None, "answered");
    let (_, third) = devices.make_code(None).unwrap();
    devices.cancel_code(second);
    assert_eq!(open(), Some(third), "the code of another window");
    devices.cancel_code(third);
    assert_eq!(open(), None, "cancelled");

    let (mut joining, now) = (Joining::default(), Instant::now());
    joining.start(None, now);
    assert_eq!(joining.ends_at(now + LIFETIME), None, "too late");
}

#[test]
fn a_new_code_and_a_cancelled_one_end_the_code_before() {
    let mut joining = Joining::default();
    let now = Instant::now();
    let first = joining.start(None, now);
    let second = joining.start(None, now);
    let old = joining.knock(&first, ANA, HERE, "iPhone", now);
    assert_eq!(refusal(old), "wrong_code");
    let ends_at = joining.ends_at(now).unwrap();
    joining.cancel(ends_at, now);
    let cancelled = joining.knock(&second, ANA, HERE, "iPhone", now);
    assert_eq!(refusal(cancelled), "code_ended");
}

#[test]
fn a_request_ends_with_its_code_and_with_the_next_one() {
    let mut joining = Joining::default();
    let made = Instant::now();
    let code = joining.start(None, made);
    let knock = joining.knock(&code, ANA, HERE, "iPhone", made).unwrap();
    assert!(joining
        .waiting(made + LIFETIME - Duration::from_secs(1))
        .is_some());
    let late = joining.accept(&knock.id, knock.number, made + LIFETIME, |_| Ok(()));
    assert_eq!(refusal(late), "request_ended");

    let code = joining.start(None, made);
    let knock = joining.knock(&code, ANA, HERE, "iPhone", made).unwrap();
    joining.start(None, made);
    let replaced = joining.accept(&knock.id, knock.number, made, |_| Ok(()));
    assert_eq!(refusal(replaced), "request_ended");
}

#[test]
fn two_devices_with_the_right_code_leave_one_request() {
    let (_folder, devices) = fixture();
    let (code, _) = devices.make_code(None).unwrap();
    let start = std::sync::Barrier::new(2);
    let knocks = std::thread::scope(|threads| {
        [HERE, THERE]
            .map(|address| {
                let (devices, code, start) = (&devices, &code, &start);
                threads.spawn(move || {
                    start.wait();
                    devices.knock(code, ANA, address, "iPhone")
                })
            })
            .map(|thread| thread.join().unwrap())
    });
    let (joined, refused): (Vec<_>, Vec<_>) = knocks.into_iter().partition(Result::is_ok);
    assert_eq!((joined.len(), refused.len()), (1, 1));
    for refused in refused {
        assert_eq!(refusal(refused), "code_ended");
    }
}

#[test]
fn a_code_tells_its_chat_without_being_used_up() {
    let mut joining = Joining::default();
    let now = Instant::now();
    let chat = Uuid::new_v4();
    let code = joining.start(Some(chat), now);
    assert_eq!(joining.opens(&code.to_lowercase(), now), Some(chat));
    assert_eq!(joining.opens("K7QF-2MXD", now), None);
    assert!(joining.knock(&code, ANA, HERE, "iPhone", now).is_ok());
    assert_eq!(joining.opens(&code, now + LIFETIME), None);
}

// ── The yes ──────────────────────────────────────────────────────────────

#[test]
fn a_device_is_in_only_after_the_yes() {
    let (folder, devices) = fixture();
    let chat = Uuid::new_v4();
    let (code, _) = devices.make_code(Some(chat)).unwrap();
    let knock = devices.knock(&code, ANA, HERE, "iPhone").unwrap();
    assert_eq!(devices.standing(&knock.secret, ANA), Standing::Waiting);
    assert!(devices.check(&knock.secret, ANA).is_err());
    assert!(!file(&folder).exists());

    devices
        .connect(&knock.id, knock.number, "Ana's phone", true)
        .unwrap();
    let caller = devices.check(&knock.secret, ANA).unwrap();
    assert_eq!(
        (caller.id.as_str(), caller.name.as_str(), caller.send),
        (knock.id.as_str(), "Ana's phone", true)
    );
    let connected = Standing::Connected {
        name: "Ana's phone".into(),
        send: true,
        open: Some(chat),
    };
    assert_eq!(devices.standing(&knock.secret, ANA), connected);

    // Another secret, or the right one with another sign-in, is nobody.
    for (secret, sign_in) in [("guess", ANA), (knock.secret.as_str(), "bob@example.com")] {
        assert!(devices.check(secret, sign_in).is_err());
        assert_eq!(devices.standing(secret, sign_in), Standing::Unknown);
    }
    let text = std::fs::read_to_string(file(&folder)).unwrap();
    assert!(!text.contains(&knock.secret) && text.contains(&sha256(&knock.secret)));
}

#[test]
fn a_wrong_number_ends_the_request() {
    let (folder, devices) = fixture();
    let knock = knock(&devices);
    let wrong = if knock.number == 99 { 98 } else { 99 };
    let answer = devices.connect(&knock.id, wrong, "iPhone", true);
    assert_eq!(refusal(answer), "wrong_number");
    let second = devices.connect(&knock.id, knock.number, "iPhone", true);
    assert_eq!(refusal(second), "already_answered");
    assert_eq!(devices.standing(&knock.secret, ANA), Standing::Refused);
    assert!(devices.check(&knock.secret, ANA).is_err());
    assert!(!file(&folder).exists());
}

#[test]
fn the_first_answer_counts() {
    let (_folder, devices) = fixture();
    let first = knock(&devices);
    devices
        .connect(&first.id, first.number, "iPhone", false)
        .unwrap();
    assert_eq!(refusal(devices.refuse(&first.id)), "already_answered");
    assert!(devices.check(&first.secret, ANA).is_ok());

    let second = knock(&devices);
    devices.refuse(&second.id).unwrap();
    let late = devices.connect(&second.id, second.number, "iPhone", true);
    assert_eq!(refusal(late), "already_answered");
    assert_eq!(devices.standing(&second.secret, ANA), Standing::Refused);

    let unknown = devices.connect(&first.id, first.number, "iPhone", true);
    assert_eq!(refusal(unknown), "request_ended");
}

#[test]
fn closing_the_code_window_ends_a_waiting_device_but_not_an_answer() {
    let (_folder, devices) = fixture();
    let end_the_code = || {
        let open = devices.overview().unwrap().code_ends_at;
        devices.cancel_code(open.unwrap());
    };
    let waiting = knock(&devices);
    end_the_code();
    assert_eq!(devices.standing(&waiting.secret, ANA), Standing::Unknown);

    let chat = Uuid::new_v4();
    let (code, ends_at) = devices.make_code(Some(chat)).unwrap();
    let knock = devices.knock(&code, ANA, HERE, "iPhone").unwrap();
    devices
        .connect(&knock.id, knock.number, "iPhone", false)
        .unwrap();
    devices.cancel_code(ends_at);
    assert!(matches!(
        devices.standing(&knock.secret, ANA),
        Standing::Connected { open: Some(open), .. } if open == chat
    ));
}

#[test]
fn a_restart_forgets_the_request_and_keeps_the_devices() {
    let (folder, devices) = fixture();
    let (_, secret) = join(&devices, "iPhone", true);
    let waiting = knock(&devices);
    let restarted = Devices::new(folder.path(), EventBus::new(16));
    assert!(restarted.check(&secret, ANA).is_ok());
    assert_eq!(restarted.standing(&waiting.secret, ANA), Standing::Unknown);
    let late = restarted.connect(&waiting.id, waiting.number, "iPhone", true);
    assert_eq!(refusal(late), "request_ended");
}

// ── A connected device ───────────────────────────────────────────────────

#[test]
fn the_right_to_send_is_kept_as_chosen_and_changes_at_once() {
    let (_folder, devices) = fixture();
    for chosen in [true, false] {
        let (device, secret) = join(&devices, "iPhone", chosen);
        assert_eq!(devices.check(&secret, ANA).unwrap().send, chosen);
        devices.update(&device.id, None, Some(!chosen)).unwrap();
        assert_eq!(devices.check(&secret, ANA).unwrap().send, !chosen);
    }
}

#[test]
fn a_removed_device_is_cut_off() {
    let (_folder, devices) = fixture();
    let (device, secret) = join(&devices, "iPhone", true);
    let (_, other_secret) = join(&devices, "iPad", true);
    let caller = devices.check(&secret, ANA).unwrap();
    let other = devices.check(&other_secret, ANA).unwrap();

    devices.remove(&device.id).unwrap();
    assert!(caller.connection.is_cancelled());
    assert!(devices.check(&secret, ANA).is_err());
    assert_eq!(devices.standing(&secret, ANA), Standing::Unknown);
    assert_eq!(refusal(devices.remove(&device.id)), "unknown_device");
    assert!(!other.connection.is_cancelled());
    assert!(devices.check(&other_secret, ANA).is_ok());
}

#[test]
fn names_are_safe_short_and_told_apart() {
    let (_folder, devices) = fixture();
    let names = ["iPhone", " iPhone ", "iPhone"].map(|name| join(&devices, name, true).0.name);
    assert_eq!(names, ["iPhone", "iPhone 2", "iPhone 3"]);
    let long = "x".repeat(MAX_NAME_CHARS);
    assert_eq!(join(&devices, &long, true).0.name, long);
    let (second, _) = join(&devices, &long, true);
    assert_eq!(second.name, format!("{} 2", &long[2..]));

    let taken = devices.update(&second.id, Some("iPhone"), None).unwrap();
    assert_eq!(taken.name, "iPhone 4");
    let own = devices.update(&second.id, Some("iPhone 4"), None).unwrap();
    assert_eq!(own.name, "iPhone 4");

    let waiting = knock(&devices);
    let too_long = "x".repeat(MAX_NAME_CHARS + 1);
    for name in ["", "  ", "a\nb", "a\u{1b}[31mb", too_long.as_str()] {
        let answer = devices.connect(&waiting.id, waiting.number, name, true);
        assert_eq!(refusal(answer), "invalid_name", "{name:?}");
        let update = devices.update(&second.id, Some(name), None);
        assert_eq!(refusal(update), "invalid_name", "{name:?}");
    }
    // A name that will not do is not a wrong number.
    assert_eq!(devices.standing(&waiting.secret, ANA), Standing::Waiting);

    for (label, shown) in [
        ("\u{7}[iPhone]\n", "iPhone"),
        ("\n ", "Phone"),
        (too_long.as_str(), long.as_str()),
    ] {
        let (code, _) = devices.make_code(None).unwrap();
        devices.knock(&code, ANA, HERE, label).unwrap();
        assert_eq!(devices.overview().unwrap().waiting.unwrap().label, shown);
    }
}

#[test]
fn every_step_is_announced_live_without_the_number() {
    let folder = tempfile::tempdir().unwrap();
    let events = EventBus::new(16);
    let mut live = events.subscribe();
    let devices = Devices::new(folder.path(), events);
    let knock = knock(&devices);
    let device = devices
        .connect(&knock.id, knock.number, "Ana's phone", true)
        .unwrap();
    devices.remove(&device.id).unwrap();
    for (what, name) in [
        ("waiting", "iPhone"),
        ("connected", "Ana's phone"),
        ("removed", "Ana's phone"),
    ] {
        let sent = live.try_recv().unwrap();
        assert_eq!(crate::event_type_name(&sent.event), "device_change");
        assert_eq!(
            serde_json::to_value(&sent.event).unwrap(),
            json!({"type": "device_change", "what": what, "name": name, "sign_in": ANA})
        );
    }
    assert!(live.try_recv().is_err());
}

// ── The file ─────────────────────────────────────────────────────────────

#[test]
fn a_device_ends_after_ninety_days_or_thirty_without_use() {
    let folder = tempfile::tempdir().unwrap();
    let list = List::new(folder.path());
    let joined = Utc::now();
    let day = |days| joined + TimeDelta::days(days);
    let almost = TimeDelta::seconds(1);

    let (request, secret) = request();
    let device = list.add(&request, "iPhone", true, joined).unwrap();
    assert_eq!(device.ends_at, day(90));
    for days in [29, 58, 87] {
        assert!(list.check(&secret, ANA, day(days)).is_some(), "{days}");
    }
    assert!(list.check(&secret, ANA, day(90) - almost).is_some());
    assert!(list.check(&secret, ANA, day(90)).is_none());
    assert!(list.connected(day(90)).unwrap().is_empty());

    // The same yes again starts over, with one entry.
    list.add(&request, "iPhone", true, joined).unwrap();
    assert_eq!(list.connected(joined).unwrap().len(), 1);
    assert!(list.check(&secret, ANA, day(30)).is_none());
    assert_eq!(
        refusal(list.update(&request.id, None, Some(true), day(30))),
        "unknown_device"
    );
    assert!(list.check(&secret, ANA, day(30) - almost).is_some());
}

#[test]
fn the_last_use_is_saved_at_most_once_an_hour() {
    let folder = tempfile::tempdir().unwrap();
    let list = List::new(folder.path());
    let joined = Utc::now();
    let (request, secret) = request();
    list.add(&request, "iPhone", true, joined).unwrap();
    let last_seen = |now| {
        assert!(list.check(&secret, ANA, now).is_some());
        list.connected(now).unwrap()[0].last_seen_at
    };
    assert_eq!(last_seen(joined + TimeDelta::minutes(59)), joined);
    let hour = joined + TimeDelta::hours(1);
    assert_eq!(last_seen(hour), hour);
    assert_eq!(last_seen(hour + TimeDelta::minutes(59)), hour);
}

#[test]
fn a_file_ocean_cannot_read_connects_nobody_and_stays_as_it_is() {
    let (folder, devices) = fixture();
    let (device, secret) = join(&devices, "iPhone", true);
    let good = saved(&folder);
    let mut half = good.clone();
    half["devices"][0].as_object_mut().unwrap().remove("send");
    let mut newer = good.clone();
    newer["version"] = json!(2);

    let unreadable = "device_list_unreadable";
    for (text, code) in [
        (String::new(), unreadable),
        ("{\"version\": 1, \"devi".to_string(), unreadable),
        ("[]".to_string(), unreadable),
        (json!({"devices": []}).to_string(), unreadable),
        (json!({"version": 1}).to_string(), unreadable),
        (half.to_string(), unreadable),
        (newer.to_string(), "device_list_from_newer_ocean"),
        (
            json!({"version": 2, "devices": "elsewhere"}).to_string(),
            "device_list_from_newer_ocean",
        ),
    ] {
        std::fs::write(file(&folder), &text).unwrap();
        assert!(devices.check(&secret, ANA).is_err(), "{text}");
        assert_eq!(devices.standing(&secret, ANA), Standing::Unknown, "{text}");
        assert_eq!(refusal(devices.overview()), code, "{text}");
        assert_eq!(refusal(devices.make_code(None)), code, "{text}");
        assert_eq!(refusal(devices.remove(&device.id)), code, "{text}");
        let update = devices.update(&device.id, None, Some(false));
        assert_eq!(refusal(update), code, "{text}");
        assert_eq!(std::fs::read_to_string(file(&folder)).unwrap(), text);
    }
}

#[test]
fn a_yes_that_cannot_be_saved_can_be_given_again() {
    let (folder, devices) = fixture();
    let knock = knock(&devices);
    std::fs::create_dir_all(file(&folder).parent().unwrap()).unwrap();
    std::fs::write(file(&folder), "damaged").unwrap();
    let failed = devices.connect(&knock.id, knock.number, "iPhone", true);
    assert_eq!(refusal(failed), "device_list_unreadable");
    std::fs::remove_file(file(&folder)).unwrap();
    devices
        .connect(&knock.id, knock.number, "iPhone", true)
        .unwrap();
    assert!(devices.check(&knock.secret, ANA).is_ok());
}

#[test]
fn what_this_ocean_does_not_know_is_saved_again_as_it_was() {
    let (folder, devices) = fixture();
    let (device, _) = join(&devices, "iPhone", true);
    let machine = json!({"id": "m1", "kind": "speaker", "host": "speaker.example", "port": 22});
    let mut list = saved(&folder);
    list["note"] = json!("kept");
    list["devices"][0]["colour"] = json!({"name": "blue"});
    list["devices"].as_array_mut().unwrap().push(machine);
    std::fs::write(file(&folder), list.to_string()).unwrap();

    devices.update(&device.id, None, Some(false)).unwrap();
    list["devices"][0]["send"] = json!(false);
    assert_eq!(saved(&folder), list);
    // It is not a phone, so it is neither shown nor removed as one.
    assert_eq!(devices.overview().unwrap().devices.len(), 1);
    assert_eq!(refusal(devices.remove("m1")), "unknown_device");
}

#[test]
fn there_is_room_for_thirty_two_devices_that_have_not_ended() {
    let folder = tempfile::tempdir().unwrap();
    let list = List::new(folder.path());
    let now = Utc::now();
    list.add(&request().0, "iPhone", true, now).unwrap();
    let mut full = saved(&folder);
    full["devices"] = vec![full["devices"][0].clone(); 32].into();
    std::fs::write(file(&folder), full.to_string()).unwrap();
    let another = list.add(&request().0, "iPhone", true, now);
    assert_eq!(refusal(another), "too_many_devices");
    let later = now + TimeDelta::days(31);
    list.add(&request().0, "iPhone", true, later).unwrap();
    assert_eq!(saved(&folder)["devices"].as_array().unwrap().len(), 1);
}

#[test]
fn two_oceans_with_one_list_do_not_undo_each_other() {
    let (folder, devices) = fixture();
    let other = Devices::new(folder.path(), EventBus::new(16));
    let (device, secret) = join(&devices, "iPhone", true);
    assert!(other.check(&secret, ANA).is_ok());
    other.remove(&device.id).unwrap();
    assert!(devices.check(&secret, ANA).is_err());

    std::thread::scope(|threads| {
        for _ in 0..4 {
            threads.spawn(|| {
                let list = List::new(folder.path());
                for _ in 0..3 {
                    list.add(&request().0, "iPhone", true, Utc::now()).unwrap();
                }
            });
        }
    });
    let names: std::collections::BTreeSet<_> = devices
        .overview()
        .unwrap()
        .devices
        .into_iter()
        .map(|device| device.name)
        .collect();
    assert_eq!(names.len(), 12);
}

#[cfg(unix)]
#[test]
fn only_the_owner_can_read_the_file() {
    use std::os::unix::fs::PermissionsExt as _;
    let (folder, devices) = fixture();
    let list = folder.path().join("devices");
    // Another part of Ocean may have made the folder before.
    std::fs::create_dir(&list).unwrap();
    std::fs::set_permissions(&list, std::fs::Permissions::from_mode(0o755)).unwrap();
    join(&devices, "iPhone", true);
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&list), 0o700);
    assert_eq!(mode(&file(&folder)), 0o600);
}

// ── The routes ───────────────────────────────────────────────────────────

pub(super) const OWNER: (&str, &str) = ("x-ocean-operator", "test-room-operator");
const COOKIE: (&str, &str) = ("cookie", "session=fixture");

pub(super) fn daemon(folder: &TempDir) -> (AppState, Router) {
    let state = crate::tests::fake_convene_state(folder);
    let app = app_of(&state);
    (state, app)
}

pub(super) fn app_of(state: &AppState) -> Router {
    crate::app_router(
        crate::BrowserOrigins::default(),
        crate::AllowedHosts::default(),
        true,
    )
    .with_state(state.clone())
}

pub(super) async fn send(
    app: &Router,
    headers: &[(&str, &str)],
    route: &str,
    body: Value,
) -> (StatusCode, Value) {
    let (method, path) = route.split_once(' ').unwrap();
    let mut request = HttpRequest::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::from(body.to_string())).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

#[tokio::test]
async fn every_route_needs_the_owner_key_and_refuses_a_cookie() {
    let folder = tempfile::tempdir().unwrap();
    let (state, app) = daemon(&folder);
    let (device, secret) = join(&state.devices, "iPhone", false);
    let waiting = knock(&state.devices);
    let decision = json!({"number": waiting.number, "send": true, "name": "iPhone"});
    for (route, body) in [
        ("GET /v1/devices".to_string(), json!({})),
        ("GET /v1/devices/access".to_string(), json!({})),
        ("POST /v1/devices/access".to_string(), json!({"on": true})),
        ("POST /v1/devices/codes".to_string(), json!({})),
        ("DELETE /v1/devices/codes".to_string(), json!({})),
        (
            format!("POST /v1/devices/{}/decision", waiting.id),
            decision,
        ),
        (
            format!("PATCH /v1/devices/{}", device.id),
            json!({"send": true}),
        ),
        (format!("DELETE /v1/devices/{}", device.id), json!({})),
    ] {
        for (headers, expected) in [
            (vec![], StatusCode::SERVICE_UNAVAILABLE),
            (vec![("x-ocean-operator", "wrong")], StatusCode::FORBIDDEN),
            (vec![OWNER, COOKIE], StatusCode::FORBIDDEN),
            (
                vec![OWNER, ("origin", "https://evil.example")],
                StatusCode::FORBIDDEN,
            ),
        ] {
            let (status, answer) = send(&app, &headers, &route, body.clone()).await;
            assert_eq!(status, expected, "{route} {headers:?} {answer}");
        }
    }
    assert!(!state.devices.check(&secret, ANA).unwrap().send);
    let standing = state.devices.standing(&waiting.secret, ANA);
    assert_eq!(standing, Standing::Waiting);
}

#[tokio::test]
async fn a_window_ends_only_its_own_code() {
    let folder = tempfile::tempdir().unwrap();
    let (_state, app) = daemon(&folder);
    let make = async || {
        send(&app, &[OWNER], "POST /v1/devices/codes", json!({}))
            .await
            .1
    };
    let end = async |body| {
        let (status, _) = send(&app, &[OWNER], "DELETE /v1/devices/codes", body).await;
        let (_, now) = send(&app, &[OWNER], "GET /v1/devices", json!({})).await;
        (status, now["code_ends_at"].clone())
    };
    let first = make().await["ends_at"].clone();
    let second = make().await["ends_at"].clone();
    for (body, status, open) in [
        (json!({}), StatusCode::BAD_REQUEST, &second),
        (json!({ "ends_at": first }), StatusCode::OK, &second),
        (json!({ "ends_at": second }), StatusCode::OK, &Value::Null),
    ] {
        assert_eq!(end(body).await, (status, open.clone()));
    }
}

/// Everything the daemon logs on this thread.
#[derive(Clone, Default)]
pub(super) struct Log(Arc<Mutex<Vec<u8>>>);

impl Log {
    pub(super) fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_owner_lets_a_device_in_and_nothing_tells_its_secrets() {
    let folder = tempfile::tempdir().unwrap();
    let (state, app) = daemon(&folder);
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    // Alone, it could miss a line that a test on another thread logs first.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    let _capture = tracing::subscriber::set_default(subscriber);

    let open = json!({"open": Uuid::new_v4()});
    let (status, made) = send(&app, &[OWNER], "POST /v1/devices/codes", open).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let code = made["code"].as_str().unwrap();
    let ends_at: DateTime<Utc> = serde_json::from_value(made["ends_at"].clone()).unwrap();
    let left = ends_at - Utc::now();
    assert!(left > TimeDelta::minutes(9) && left <= TimeDelta::minutes(10));

    let _ = state.devices.knock("K7QF-2MXD", ANA, HERE, "iPhone");
    let knock = state.devices.knock(code, ANA, HERE, "iPhone").unwrap();
    let (_, waiting) = send(&app, &[OWNER], "GET /v1/devices", json!({})).await;
    let access = json!({
        "on": false, "address": null, "sign_in": null, "web_app": null, "problem": null,
    });
    assert_eq!(
        waiting,
        json!({
            "ok": true,
            "access": access,
            "devices": [],
            "machines": [],
            "joining": null,
            "waiting": {"id": knock.id, "sign_in": ANA, "label": "iPhone", "machine": null},
            "code_ends_at": made["ends_at"],
        })
    );
    let mut told = vec![waiting.to_string()];

    let decision = format!("POST /v1/devices/{}/decision", knock.id);
    let yes = json!({"number": knock.number, "send": false, "name": "Ana's phone"});
    let (status, answer) = send(&app, &[OWNER], &decision, yes.clone()).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let mut device = answer["device"].clone();
    told.push(answer.to_string());
    let (status, late) = send(&app, &[OWNER], &decision, yes).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(late["error"], "already_answered");
    assert!(!state.devices.check(&knock.secret, ANA).unwrap().send);

    let route = format!("PATCH /v1/devices/{}", knock.id);
    let change = json!({"send": true, "name": "Phone"});
    let (status, answer) = send(&app, &[OWNER], &route, change).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    told.push(answer.to_string());
    assert!(state.devices.check(&knock.secret, ANA).unwrap().send);

    let (_, listed) = send(&app, &[OWNER], "GET /v1/devices", json!({})).await;
    device["send"] = json!(true);
    device["name"] = json!("Phone");
    assert_eq!(
        listed,
        json!({
            "ok": true,
            "access": access,
            "devices": [device],
            "machines": [],
            "joining": null,
            "waiting": null,
            "code_ends_at": null,
        })
    );
    let shown: Vec<_> = device.as_object().unwrap().keys().collect();
    assert_eq!(
        shown,
        [
            "created_at",
            "ends_at",
            "id",
            "kind",
            "last_seen_at",
            "name",
            "send",
            "sign_in"
        ]
    );
    told.push(listed.to_string());

    let route = format!("DELETE /v1/devices/{}", knock.id);
    let (status, answer) = send(&app, &[OWNER], &route, json!({})).await;
    assert_eq!((status, answer), (StatusCode::OK, json!({"ok": true})));
    assert!(state.devices.check(&knock.secret, ANA).is_err());
    std::fs::write(file(&folder), "damaged").unwrap();
    let (status, answer) = send(&app, &[OWNER], "GET /v1/devices", json!({})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(answer["error"], "device_list_unreadable");

    let log = log.text();
    assert!(log.contains("/v1/devices") && log.contains("device_list_unreadable"));
    let number = knock.number.to_string();
    let told_number = log
        .replace(folder.path().to_str().unwrap(), "")
        .split(|c: char| c.is_whitespace() || "(){}[],".contains(c))
        // A duration and a time can hold any number.
        .filter(|word| !word.starts_with("latency="))
        .filter(|word| DateTime::parse_from_rfc3339(word).is_err())
        .any(|word| {
            word.split(|c: char| !c.is_ascii_alphanumeric())
                .any(|part| part == number)
        });
    assert!(!told_number, "{number} in {log}");
    told.push(log);
    let hash = sha256(&knock.secret);
    for text in told {
        for private in [code, &code.replace('-', ""), &knock.secret, &hash] {
            assert!(!text.contains(private), "{private} in {text}");
        }
    }
}

#[tokio::test]
async fn a_decision_is_a_whole_yes_or_a_plain_no() {
    let folder = tempfile::tempdir().unwrap();
    let (state, app) = daemon(&folder);
    let knock = knock(&state.devices);
    let route = format!("POST /v1/devices/{}/decision", knock.id);
    for body in [
        json!({}),
        json!({"refuse": false}),
        json!({"number": knock.number}),
        json!({"number": knock.number, "send": true}),
        json!({"number": knock.number, "send": true, "name": "iPhone", "refuse": true}),
        json!({"number": 300, "send": true, "name": "iPhone"}),
        json!({"refuse": true, "why": "unknown"}),
        json!([knock.number, true, "iPhone", false]),
    ] {
        let (status, answer) = send(&app, &[OWNER], &route, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(answer["error"], "invalid_request", "{body}");
    }
    let standing = state.devices.standing(&knock.secret, ANA);
    assert_eq!(standing, Standing::Waiting);

    let (status, _) = send(&app, &[OWNER], &route, json!({"refuse": true})).await;
    assert_eq!(status, StatusCode::OK);
    let standing = state.devices.standing(&knock.secret, ANA);
    assert_eq!(standing, Standing::Refused);

    let code = json!({"open": "../elsewhere"});
    let (status, _) = send(&app, &[OWNER], "POST /v1/devices/codes", code).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
