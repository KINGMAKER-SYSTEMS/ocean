use std::{
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};

use axum::{body::Body, http::Request, Extension};
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use tower::ServiceExt as _;

use super::*;
use crate::{
    github::GitHubService, project_registry::implicit_tests::chat_in_repository,
    tests::process_env_guard_async, AppState,
};

/// Stands in for `gh`: it writes down its arguments and prints the file `answer`.
/// With a file `slow` it starts another program first and waits for it.
const PROGRAM: &str = r#"#!/bin/sh
dir=${0%/*}
printf '%s\n' "$@" > "$dir/arguments"
if [ -e "$dir/slow" ]; then
  sleep 300 &
  echo $! > "$dir/child"
  wait
fi
cat "$dir/answer"
exit "$(cat "$dir/code")"
"#;

struct Fixture {
    temp: tempfile::TempDir,
    state: AppState,
    project: uuid::Uuid,
}

impl Fixture {
    fn new(answer: &str, code: i32) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::tests::fake_convene_state(&temp);
        chat_in_repository(&state, &temp.path().join("app"));
        let projects = state.runtime.list_projects_page(None, None).unwrap();
        let fixture = Self {
            project: projects.items[0].id,
            temp,
            state,
        };
        std::fs::write(fixture.path("answer"), answer).unwrap();
        std::fs::write(fixture.path("code"), code.to_string()).unwrap();
        // Written by another program: one that a parallel test starts at this moment
        // would inherit the open file, and an open file cannot be run.
        let write = "printf %s \"$1\" > \"$2\" && chmod 700 \"$2\"";
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", write, "sh", PROGRAM]);
        assert!(shell.arg(fixture.path("gh")).status().unwrap().success());
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    async fn pulls(&self, limit: Duration) -> (StatusCode, Value) {
        // Nothing listens there, so an answer can only come from the program.
        let mut service = GitHubService::with_test_config("http://127.0.0.1:1", limit, limit);
        service.gh = Some(self.path("gh").into());
        let app = crate::app_router(
            crate::cors::BrowserOrigins::default(),
            crate::host_guard::AllowedHosts::default(),
            true,
        )
        .with_state(self.state.clone())
        .layer(Extension(service));
        let uri = format!("/v1/repo/github/{}/pulls?state=all&page=2", self.project);
        let request = Request::get(uri).body(Body::empty()).unwrap();
        let response = app.oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }
}

const LIMIT: Duration = Duration::from_secs(60);

#[tokio::test]
async fn a_private_repository_is_read_with_the_login_of_gh() {
    let _git = process_env_guard_async().await;
    let answer = "HTTP/2.0 200 OK\nX-Ratelimit-Remaining: 4999\r\n\
        Link: <https://api.github.com/x?page=3>; rel=\"next\"\r\n\r\n[]";
    let fixture = Fixture::new(answer, 0);
    let (status, body) = fixture.pulls(LIMIT).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["pulls"], json!([]));
    assert_eq!(body["has_more"], true);
    assert_eq!(body["rate"]["remaining"], 4999);
    let arguments = fixture.read("arguments");
    assert!(
        arguments.starts_with("api\n--method\nGET\n--hostname\ngithub.com\n"),
        "{arguments}"
    );
    assert_eq!(
        arguments.lines().last(),
        Some("/repos/Team/App/pulls?state=all&page=2&per_page=10")
    );
}

#[tokio::test]
async fn what_github_refuses_keeps_its_reason() {
    let _git = process_env_guard_async().await;
    let answer = "HTTP/2.0 404 Not Found\nServer: github.com\r\n\r\n{\"message\":\"no\"}";
    let (status, body) = Fixture::new(answer, 1).pulls(LIMIT).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found_or_private");
}

#[tokio::test]
async fn a_program_without_a_login_or_none_at_all_is_an_error_that_says_so() {
    let _git = process_env_guard_async().await;
    let fixture = Fixture::new("", 4);
    for _ in 0..2 {
        let (status, body) = fixture.pulls(LIMIT).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        let message = body["error"]["surface_message"].as_str().unwrap();
        assert!(message.contains("logged in"), "{message}");
        let _ = std::fs::remove_file(fixture.path("gh"));
    }
}

#[tokio::test]
async fn an_answer_above_the_limit_is_refused() {
    let _git = process_env_guard_async().await;
    let body = "x".repeat(MAX_UPSTREAM_BYTES + 1);
    let fixture = Fixture::new(&format!("HTTP/2.0 200 OK\n\r\n{body}"), 0);
    let (status, body) = fixture.pulls(LIMIT).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        body["error"]["surface_message"],
        "GitHub response too large"
    );
}

#[tokio::test]
async fn a_program_that_hangs_ends_with_everything_it_started() {
    let _git = process_env_guard_async().await;
    let fixture = Fixture::new("", 0);
    std::fs::write(fixture.path("slow"), "").unwrap();
    let (status, body) = fixture.pulls(Duration::from_secs(5)).await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{body}");
    let child = fixture.read("child");
    assert!(!child.is_empty(), "the program did not start in time");
    let begin = Instant::now();
    let alive = || {
        let mut kill = Command::new("/bin/kill");
        let kill = kill.args(["-0", child.trim()]).stderr(Stdio::null());
        kill.status().unwrap().success()
    };
    while alive() {
        assert!(begin.elapsed() < Duration::from_secs(30), "it still runs");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
