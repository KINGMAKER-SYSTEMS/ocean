//! A folder on a disk that does not answer holds up neither the rooms nor their agents.

use std::time::{Duration, Instant};

use super::*;
use crate::room_agent_schedule::{run_pass, TickOutcome, TickSkip};
use ocean_spawn::folder::dead_disk::DeadDisk;
use ocean_store::{
    GrantRoomResourceInput, PutRoomProfileInput, ResourceAccessMode, ResourceStatus,
    RoomResourceGrant, SetResourceStatusInput,
};
use tokio::time::{sleep, timeout};

const TOLD: &str = "helper cannot work: the disk with its folder does not answer.";
/// Far more than anything here takes that does not wait for a disk.
const SOON: Duration = Duration::from_secs(5);
const A_MOMENT: Duration = Duration::from_millis(300);

const ENV: &[&str] = &[
    "OCEAN_CONFIG_DIR",
    "OCEAN_MODEL",
    "OCEAN_YOLO",
    "OCEAN_AGENTS_DIR",
    "OCEAN_AUTH_FILE",
    "OCEAN_CODEX_AUTH_FILE",
];

/// A folder of this name, without links.
fn folder(tmp: &tempfile::TempDir, name: &str) -> String {
    let folder = tmp.path().join(name);
    std::fs::create_dir(&folder).unwrap();
    canonical_test_workspace(&folder)
}

fn disk_of(folder: &str) -> DeadDisk {
    DeadDisk::with(folder.to_owned().leak())
}

fn texts(state: &AppState, key: &RoomKey) -> Vec<String> {
    let rows = state.rooms.read(|store| store.transcript(key, None));
    let rows = projected_transcript(rows.unwrap()).into_iter();
    rows.map(|row| row.body).collect()
}

/// Share this folder with the agent and make it the one that its turns run in.
fn share(state: &AppState, key: &RoomKey, folder: &str) -> RoomResourceGrant {
    let id = || Uuid::new_v4().to_string();
    let input = GrantRoomResourceInput {
        display_name: "source".into(),
        local_root: folder.into(),
        access_mode: ResourceAccessMode::Read,
        authorized_agent_member_ids: vec!["helper".into()],
        expires_at: None,
        granted_by: "fixture-operator".into(),
        decision_id: id(),
        request_digest: id(),
    };
    let shared = state.rooms.write(|store| {
        let (grant, ..) = store.grant_room_resource(key, input, Utc::now())?;
        let profile = PutRoomProfileInput {
            repos: vec![],
            tools: vec![],
            credential_slots: vec![],
            default_resource_id: Some(grant.resource_id.clone()),
            agent_defaults: Default::default(),
            agent_mention_convening: false,
            updated_by: "fixture-operator".into(),
            decision_id: id(),
            request_digest: id(),
        };
        store.put_room_profile(key, profile, Utc::now())?;
        Ok::<_, RoomStoreError>(grant)
    });
    shared.unwrap()
}

fn take_back(state: &AppState, key: &RoomKey, grant: &RoomResourceGrant) {
    let input = SetResourceStatusInput {
        status: ResourceStatus::Suspended,
        actor: "fixture-operator".into(),
        decision_id: Uuid::new_v4().to_string(),
        request_digest: "take-back".into(),
    };
    let id = &grant.resource_id;
    let taken = state
        .rooms
        .write(|store| store.set_room_resource_status(key, id, input, Utc::now()));
    assert_eq!(taken.unwrap().0.status, ResourceStatus::Suspended);
}

async fn turn_cwd(state: &AppState, key: &RoomKey) -> TurnCwd {
    let folders = state.rooms.read(|store| turn_folders(store, key, "helper"));
    let there = resolve_turn_cwd(folders.unwrap()).await;
    there.unwrap().expect("the folder is there")
}

/// Neither a mention nor a schedule leaves anything behind that waits, and the room is
/// told each time. Whoever asks later hears it at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_is_refused_and_its_room_told_while_the_disk_does_not_answer() {
    let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
    let _restore = TestEnvRestore::capture(ENV);
    let tmp = tempfile::tempdir().unwrap();
    let state = crate::tests::isolated_room_fixture_state(&tmp);
    let key = RoomKey::new("silent");
    drop(admitted_execution_fixture(&state, &tmp, &key).await);
    let silent = folder(&tmp, "silent-room");
    let schedule = RoomAgentSchedule {
        every_minutes: 60,
        daily_cap: 24,
        quiet_hours: None,
    };
    let settings = RoomAgentSettings {
        schedule: Some(schedule),
        ..Default::default()
    };
    let bound = state.rooms.write(|store| {
        store.put_room_agent_settings(&key, "helper", &settings)?;
        store.update(&key, None, None, Some(Some(silent.clone())), Utc::now())
    });
    bound.unwrap();
    let start = "2026-12-03T12:00:00Z"
        .parse::<chrono::DateTime<Utc>>()
        .unwrap();
    let hour = chrono::Duration::hours(1);
    run_pass(&state, start).await;

    let disk = disk_of(&silent);
    let total = state.turn_limiter.available_permits();
    let mention = || async {
        let request =
            json!({ "author_id": "human", "author_kind": "human", "body": "@helper hello" });
        let request = Json(serde_json::from_value(request).unwrap());
        room_post_message(State(state.clone()), Path("silent".into()), request).await
    };
    let others = async {
        sleep(A_MOMENT).await;
        assert_eq!(disk.looks(), (1, 1), "all of them ask once");
        assert!(!state.rooms.is_busy());
        assert!(!texts(&state, &key).contains(&TOLD.to_owned()));
    };
    let (first, second, passed, ()) =
        tokio::join!(mention(), mention(), run_pass(&state, start + hour), others);
    assert_eq!(first.0, StatusCode::CREATED);
    assert_eq!(second.0, StatusCode::CREATED);
    assert_eq!(passed[0].2, TickOutcome::Skipped(TickSkip::Refused));

    let begun = Instant::now();
    assert_eq!(mention().await.0, StatusCode::CREATED);
    assert!(begun.elapsed() < SOON, "{:?}", begun.elapsed());
    let passed = run_pass(&state, start + hour).await;
    assert_eq!(passed[0].2, TickOutcome::Skipped(TickSkip::NotDue));

    let texts = texts(&state, &key);
    let told = texts.iter().filter(|text| *text == TOLD).count();
    assert_eq!(told, 4, "{texts:?}");
    assert!(texts.iter().all(|text| !text.contains(&silent)));
    assert!(state.requests.read().await.is_empty());
    assert_eq!(state.turn_limiter.available_permits(), total);
    assert_eq!(disk.looks(), (1, 1));
}

/// Whoever wrote closes the page while the disk wakes up. A second try of the same message
/// wakes nobody, so the first has to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mention_wakes_its_agent_also_when_nobody_waits_for_the_answer() {
    let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
    let _restore = TestEnvRestore::capture(ENV);
    let tmp = tempfile::tempdir().unwrap();
    let state = crate::tests::isolated_room_fixture_state(&tmp);
    let key = RoomKey::new("left");
    drop(admitted_execution_fixture(&state, &tmp, &key).await);
    let waking = folder(&tmp, "left-room");
    let bound = state
        .rooms
        .write(|store| store.update(&key, None, None, Some(Some(waking.clone())), Utc::now()));
    bound.unwrap();
    let _disk = DeadDisk::waking(waking.leak(), Duration::from_secs(1));
    let request = json!({ "author_id": "human", "author_kind": "human", "body": "@helper hello" });
    let request = Json(serde_json::from_value(request).unwrap());
    let post = room_post_message(State(state.clone()), Path("left".into()), request);
    assert!(timeout(A_MOMENT, post).await.is_err(), "it waits");
    let begun = Instant::now();
    let woken = |text: &String| text.starts_with("auto-convene: helper");
    while !texts(&state, &key).iter().any(woken) {
        assert!(begun.elapsed() < SOON, "{:?}", texts(&state, &key));
        sleep(Duration::from_millis(20)).await;
    }
}

/// The room takes the folder back while its disk wakes up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_that_was_taken_back_while_its_disk_woke_up_gets_no_turn() {
    let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
    let _restore = TestEnvRestore::capture(ENV);
    let tmp = tempfile::tempdir().unwrap();
    let state = crate::tests::isolated_room_fixture_state(&tmp);
    let key = RoomKey::new("waking");
    let total = state.turn_limiter.available_permits();
    let (admission, permit) = admitted_execution_fixture(&state, &tmp, &key).await;
    let shared = folder(&tmp, "waking-room");
    let grant = share(&state, &key, &shared);
    let _disk = DeadDisk::slow(shared.leak(), Duration::from_secs(1));
    let agent = RoomParticipant {
        id: "helper".into(),
        kind: RoomParticipantKind::Agent,
        display_name: "Helper".into(),
    };
    let request = Uuid::new_v4();
    let turn = spawn_room_agent_turn(
        state.clone(),
        admission,
        permit,
        agent,
        SCHEDULED_TURN_SEQ,
        None,
        request,
        None,
        None,
    );
    let owner = async {
        sleep(A_MOMENT).await;
        take_back(&state, &key, &grant);
    };
    let (turn, ()) = tokio::join!(turn, owner);
    let code = turn.unwrap_err().code();
    assert_eq!(code, "authority_changed_before_registration");
    assert!(state.requests.read().await.is_empty());
    assert_eq!(state.turn_limiter.available_permits(), total);
}

/// What the room stored counts at once, whatever the disk says.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_loses_its_folder_also_while_the_disk_does_not_answer() {
    let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
    let _restore = TestEnvRestore::capture(ENV);
    let tmp = tempfile::tempdir().unwrap();
    let state = crate::tests::isolated_room_fixture_state(&tmp);
    let key = RoomKey::new("watched");
    let (admission, _permit) = admitted_execution_fixture(&state, &tmp, &key).await;
    let watch = |turn_cwd: TurnCwd| {
        let cancel = CancellationToken::new();
        let authority = RoomOperationAuthority::from_admission(&state, &admission, cancel.clone());
        let done = CancellationToken::new();
        let watcher = watch_room_request(state.clone(), authority, turn_cwd, Uuid::new_v4(), done);
        (tokio::spawn(watcher), cancel)
    };
    let ends = |watcher: tokio::task::JoinHandle<()>| async {
        let ended = timeout(SOON, watcher).await;
        ended.expect("the watcher ends the turn").unwrap();
    };

    let shared = folder(&tmp, "watched-room");
    let grant = share(&state, &key, &shared);
    let (watcher, cancel) = watch(turn_cwd(&state, &key).await);
    sleep(A_MOMENT).await;
    let disk = disk_of(&shared);
    sleep(A_MOMENT).await;
    assert_eq!(disk.looks(), (1, 1));
    assert!(!cancel.is_cancelled(), "a disk may answer again");
    take_back(&state, &key, &grant);
    ends(watcher).await;
    assert!(cancel.is_cancelled());
    drop(disk);

    // The room's own folder comes next, and is another one all of a sudden.
    let own = folder(&tmp, "own-room");
    let bound = state
        .rooms
        .write(|store| store.update(&key, None, None, Some(Some(own.clone())), Utc::now()));
    bound.unwrap();
    let (watcher, cancel) = watch(turn_cwd(&state, &key).await);
    sleep(A_MOMENT).await;
    assert!(!cancel.is_cancelled());
    std::fs::rename(&own, format!("{own}-moved")).unwrap();
    std::os::unix::fs::symlink(&shared, &own).unwrap();
    ends(watcher).await;
    assert!(cancel.is_cancelled());
}

/// The routes that name a folder say so, change nothing and keep nobody waiting.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_room_gets_no_folder_whose_disk_does_not_answer() {
    let _guard = AUTO_CONVENE_ENV_LOCK.lock().await;
    let _restore = TestEnvRestore::capture(ENV);
    let tmp = tempfile::tempdir().unwrap();
    let state = crate::tests::isolated_room_fixture_state(&tmp);
    let key = RoomKey::new("den");
    create_plain_room(&state, &key);
    let silent = folder(&tmp, "silent-den");
    let ask = |method: &'static str, path: &'static str, body: Value| {
        let request = axum::http::Request::builder()
            .method(method)
            .uri(format!("/v1/rooms/persistent{path}"))
            .header("content-type", "application/json")
            .header("x-ocean-operator", "test-room-operator")
            .body(Body::from(body.to_string()));
        let answer = crate::room_routes()
            .with_state(state.clone())
            .oneshot(request.unwrap());
        async {
            let answer = answer.await.unwrap();
            let status = answer.status();
            let bytes = axum::body::to_bytes(answer.into_body(), 1 << 20).await;
            let body = serde_json::from_slice::<Value>(&bytes.unwrap()).unwrap();
            (status, body)
        }
    };
    let grant = json!({
        "decision_id": Uuid::new_v4().to_string(),
        "display_name": "source",
        "local_root": silent,
        "access_mode": "read",
    });
    let resources = || ask("POST", "/den/resources", grant.clone());

    let disk = disk_of(&silent);
    let others = async {
        sleep(A_MOMENT).await;
        assert_eq!(disk.looks(), (1, 1), "all of them ask once");
        assert!(!state.rooms.is_busy());
        let (status, body) = timeout(SOON, ask("PATCH", "/den", json!({ "name": "Den" })))
            .await
            .expect("the room can be changed meanwhile");
        assert_eq!(status, StatusCode::OK, "{body}");
    };
    let new = json!({ "key": "new", "name": "New", "workspace_root": silent });
    let (created, bound, granted, ()) = tokio::join!(
        ask("POST", "", new),
        ask("PATCH", "/den", json!({ "workspace_root": silent })),
        resources(),
        others
    );
    let refused = json!({ "ok": false, "error": "folder_does_not_answer" });
    let refused = (StatusCode::BAD_REQUEST, refused);
    assert_eq!([&created, &bound, &granted], [&refused; 3]);
    state.rooms.read(|store| {
        assert!(store.get(&RoomKey::new("new")).unwrap().is_none());
        let room = store.get(&key).unwrap().unwrap().room;
        assert_eq!(room.workspace_root, None);
        assert!(store.room_resource_grants(&key).unwrap().is_empty());
    });

    // The same decision is still open once the disk answers, and is used up only once.
    drop(disk);
    for (status, created) in [(StatusCode::CREATED, true), (StatusCode::OK, false)] {
        let granted = timeout(SOON, async {
            loop {
                let granted = resources().await;
                if granted != refused {
                    return granted;
                }
                sleep(A_MOMENT).await;
            }
        });
        let (answered, body) = granted.await.expect("the disk answers again");
        assert_eq!((answered, &body["created"]), (status, &json!(created)));
    }
}
