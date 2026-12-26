//! What a client sees of a Git repository that nobody registered. The tests of a
//! slow Git put another `git` into the PATH of this process, so each test here
//! holds the lock that they hold.

use std::collections::HashMap;

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
};
use http_body_util::BodyExt as _;
use ocean_agent::dead_disk::DeadDisk;
use serde_json::{json, Value};
use tower::ServiceExt as _;

use crate::{tests::process_env_guard_async, AppState};

/// Start a chat in a new repository with this `origin`. Returns its folder.
pub(crate) fn chat_in_repository(state: &AppState, folder: &std::path::Path) -> String {
    std::fs::create_dir(folder).unwrap();
    let folder = folder.canonicalize().unwrap();
    let origin = "https://github.com/Team/App.git";
    for args in [&["init", "-q"][..], &["remote", "add", "origin", origin]] {
        let mut git = std::process::Command::new("git");
        let status = git.arg("-C").arg(&folder).args(args).status();
        assert!(status.unwrap().success(), "git {args:?}");
    }
    let folder = folder.to_string_lossy().into_owned();
    state.runtime.create_session(&folder, None).unwrap();
    folder
}

async fn send(state: &AppState, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let app = crate::app_router(
        crate::cors::BrowserOrigins::default(),
        crate::host_guard::AllowedHosts::default(),
        true,
    )
    .with_state(state.clone());
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn a_repository_with_a_chat_is_a_project_for_every_client() {
    let _git = process_env_guard_async().await;
    let temp = tempfile::tempdir().unwrap();
    let state = crate::tests::fake_convene_state(&temp);
    let folder = chat_in_repository(&state, &temp.path().join("app"));
    let chat = state.runtime.list_sessions(None).unwrap()[0].id;

    let (_, projects) = send(&state, "GET", "/v1/projects", Value::Null).await;
    let project = &projects["projects"][0];
    assert!(projects["projects"][1].is_null(), "{projects}");
    let id = project["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{projects}"));
    assert_eq!(project["implicit"], true);
    assert_eq!(project["name"], "app");
    assert_eq!(project["workspace_root"], folder);
    assert!(project["git_branch"].is_string(), "{project}");
    assert_eq!(project["git_dirty"], Value::Null, "Git was started");
    assert_eq!(project["worktrees"], json!([]));

    let owner = json!({ "id": id, "name": "app" });
    let (_, chats) = send(&state, "GET", "/v1/agent/sessions?all=1", Value::Null).await;
    assert_eq!(chats["sessions"][0]["owning_project"], owner);
    let uri = format!("/v1/sessions/{chat}");
    let (_, detail) = send(&state, "GET", &uri, Value::Null).await;
    assert_eq!(detail["session"]["owning_project"], owner, "{detail}");
    let uri = format!("/v1/projects/{id}");
    let (_, detail) = send(&state, "GET", &uri, Value::Null).await;
    assert_eq!(detail["project"]["id"], id);
    assert_eq!(detail["sessions"][0]["id"], json!(chat));

    // A client that selected it names it when it starts a chat.
    let (status, chat) = send(
        &state,
        "POST",
        "/v1/agent/sessions",
        json!({ "workspace_root": "", "project_id": id }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{chat}");
    assert_eq!(chat["cwd"], folder);
}

#[tokio::test]
async fn registering_the_folder_takes_the_place_of_the_implicit_project() {
    let _git = process_env_guard_async().await;
    let temp = tempfile::tempdir().unwrap();
    let state = crate::tests::fake_convene_state(&temp);
    let folder = chat_in_repository(&state, &temp.path().join("app"));
    let (_, projects) = send(&state, "GET", "/v1/projects", Value::Null).await;
    let implicit = projects["projects"][0]["id"].as_str();
    let implicit = implicit.unwrap_or_else(|| panic!("{projects}"));

    let uri = format!("/v1/projects/{implicit}");
    let (status, _) = send(&state, "PATCH", &uri, json!({ "name": "new" })).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = send(&state, "DELETE", &uri, Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(state.runtime.list_projects().unwrap().is_empty());

    let new = json!({ "name": "mine", "workspace_root": folder });
    let (_, created) = send(&state, "POST", "/v1/projects", new).await;
    let (_, projects) = send(&state, "GET", "/v1/projects", Value::Null).await;
    assert_eq!(projects["projects"].as_array().unwrap().len(), 1);
    assert_eq!(projects["projects"][0]["id"], created["project"]["id"]);
    assert_eq!(projects["projects"][0].get("implicit"), None);
}

/// A client keeps the id of the project that somebody selected, and sends it with
/// every message. The repository gets another one when its origin changes.
#[tokio::test]
async fn an_id_that_a_repository_had_before_refuses_nothing() {
    let _git = process_env_guard_async().await;
    let temp = tempfile::tempdir().unwrap();
    let state = crate::tests::fake_convene_state(&temp);
    let folder = chat_in_repository(&state, &temp.path().join("app"));
    let chat = state.runtime.list_sessions(None).unwrap()[0].id;
    let first_id = async || {
        // Reading the chat looks at its folder again.
        let uri = format!("/v1/sessions/{chat}");
        send(&state, "GET", &uri, Value::Null).await;
        let (_, projects) = send(&state, "GET", "/v1/projects", Value::Null).await;
        let id = projects["projects"][0]["id"].as_str();
        let id = id.unwrap_or_else(|| panic!("{projects}"));
        id.parse::<uuid::Uuid>().unwrap()
    };
    let start = async |id: uuid::Uuid, folder: &str| {
        let body = json!({ "workspace_root": folder, "project_id": id });
        send(&state, "POST", "/v1/agent/sessions", body).await.0
    };
    let scope = |id| crate::resolved_lifecycle_project_id(&state, Some(id), &folder);

    let old = first_id().await;
    let config = std::path::Path::new(&folder).join(".git/config");
    let moved = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, moved.replace("Team/App", "Team/Moved")).unwrap();
    assert_ne!(first_id().await, old);
    assert_eq!(scope(old), Ok(None));
    assert_eq!(start(old, &folder).await, StatusCode::OK);
    // Without a folder nothing says where to work.
    assert_eq!(start(old, "").await, StatusCode::BAD_REQUEST);

    let new = json!({ "name": "mine", "workspace_root": folder });
    send(&state, "POST", "/v1/projects", new).await;
    let registered = first_id().await;
    assert_eq!(scope(old), Ok(Some(registered)));
    assert_eq!(start(old, &folder).await, StatusCode::OK);
}

/// A registered project below the top of a repository keeps its chats: the
/// repository around it is no other project that the turn would belong to.
#[tokio::test]
async fn a_registered_folder_inside_a_repository_still_owns_its_chats() {
    let _git = process_env_guard_async().await;
    let temp = tempfile::tempdir().unwrap();
    let state = crate::tests::fake_convene_state(&temp);
    let folder = chat_in_repository(&state, &temp.path().join("app"));
    let part = format!("{folder}/part");
    let new = json!({ "name": "part", "workspace_root": part });
    let (_, created) = send(&state, "POST", "/v1/projects", new).await;
    let id = &created["project"]["id"];
    let expected = id.as_str().unwrap().parse().unwrap();
    for named in [None, Some(expected)] {
        let scope = crate::resolved_lifecycle_project_id(&state, named, &part);
        assert_eq!(scope, Ok(Some(expected)));
    }
}

/// An external disk may need five seconds to wake up. Until then nobody can tell whose
/// folder it is, and then everybody can.
#[tokio::test]
async fn a_disk_that_wakes_up_does_not_change_whose_folder_it_is() {
    let _git = process_env_guard_async().await;
    let temp = tempfile::tempdir().unwrap();
    let state = crate::tests::fake_convene_state(&temp);
    let folder = chat_in_repository(&state, &temp.path().join("app"));
    let new = json!({ "name": "app", "workspace_root": folder });
    let (_, created) = send(&state, "POST", "/v1/projects", new).await;
    let other = temp.path().join("waking-scope");
    std::fs::create_dir(&other).unwrap();
    let _disk = DeadDisk::waking("/waking-scope", std::time::Duration::from_secs(5));
    let id = &created["project"]["id"];
    let chat = json!({ "workspace_root": other, "project_id": id });
    let (status, answer) = send(&state, "POST", "/v1/agent/sessions", chat).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
}

/// Nobody asks Git or the folder itself for the branch of a project whose disk does not
/// answer: whoever does that waits for ever, and with the daemon's threads the daemon.
#[tokio::test]
async fn a_project_on_a_disk_that_does_not_answer_is_listed_without_its_branch() {
    let _git = process_env_guard_async().await;
    let temp = tempfile::tempdir().unwrap();
    let state = crate::tests::fake_convene_state(&temp);
    let folders = ["app", "silent-app"].map(|name| temp.path().join(name));
    let [app, silent] = folders.map(|folder| chat_in_repository(&state, &folder));
    let listed = async || {
        let (status, page) = send(&state, "GET", "/v1/projects", Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        let projects = page["projects"].as_array().unwrap().clone().into_iter();
        let branch = |project: Value| {
            let folder = project["workspace_root"].as_str().unwrap().to_owned();
            (folder, project["git_branch"].is_string())
        };
        projects.map(branch).collect::<HashMap<_, _>>()
    };
    // Both have the same address, so one of them stands for the project.
    let mut git = std::process::Command::new("git");
    let git = git.arg("-C").arg(&silent);
    let status = git.args(["remote", "set-url", "origin", "https://example.com/other"]);
    assert!(status.status().unwrap().success());
    let all = [(app.clone(), true), (silent.clone(), true)];
    assert_eq!(listed().await, HashMap::from(all));

    let disk = DeadDisk::with("/silent-app");
    let without = HashMap::from([(app, true), (silent, false)]);
    for _ in 0..2 {
        assert_eq!(listed().await, without);
    }
    assert_eq!(disk.looks().0, 1);
}
