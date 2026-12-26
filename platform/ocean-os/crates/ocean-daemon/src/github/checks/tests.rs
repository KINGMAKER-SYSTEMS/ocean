use std::process::Command;

use serde_json::json;

use super::*;
use crate::tests::process_env_guard_async;

/// Stands in for `gh`: it writes down what it is asked and prints the file for that list.
const PROGRAM: &str = r#"#!/bin/sh
dir=${0%/*}
for asked; do :; done
printf '%s\n' "$asked" >> "$dir/asked"
list=${asked##*/}
cat "$dir/gh-${list%%\?*}-${asked##*page=}" 2>/dev/null || cat "$dir/gh-${list%%\?*}"
"#;

pub(crate) struct Gh(PathBuf);

impl Gh {
    pub(crate) fn in_folder(folder: &Path) -> Self {
        std::fs::write(folder.join("program"), PROGRAM).unwrap();
        // Copied by another program: one that a parallel test starts at this moment would
        // inherit the open file, and an open file cannot be run.
        let mut copy = Command::new("/bin/sh");
        copy.args(["-c", "cp program gh && chmod 700 gh"]);
        assert!(copy.current_dir(folder).status().unwrap().success());
        let gh = Self(folder.into());
        gh.has(&[]);
        gh
    }

    fn checks(&self) -> Arc<Checks> {
        Arc::new(Checks::of(self.0.join("gh")))
    }

    /// What it says for one list. The next question gets all of it or nothing of it.
    fn says(&self, list: &str, status: &str, body: &Value) {
        let new = self.0.join("new");
        let answer = format!("HTTP/2.0 {status}\r\n\r\n{body}");
        std::fs::write(&new, answer).unwrap();
        std::fs::rename(new, self.0.join(format!("gh-{list}"))).unwrap();
    }

    /// One suite of GitHub Actions with these check runs and how they ended.
    pub(crate) fn has(&self, runs: &[(&str, Option<&str>)]) {
        let is_done = runs.iter().all(|run| run.1.is_some());
        let suites = match runs.len() {
            0 => json!([]),
            count => json!([suite(is_done, count)]),
        };
        let runs: Vec<_> = runs
            .iter()
            .enumerate()
            .map(|(id, (name, result))| run(id, name, *result))
            .collect();
        self.says("check-suites", "200 OK", &json!({ "check_suites": suites }));
        self.says("check-runs", "200 OK", &json!({ "check_runs": runs }));
        // GitHub calls a commit without a status pending.
        let none = json!({ "state": "pending", "statuses": [] });
        self.says("status", "200 OK", &none);
    }

    fn asked(&self) -> Vec<String> {
        let asked = std::fs::read_to_string(self.0.join("asked"));
        let asked = asked.unwrap_or_default();
        asked.lines().map(str::to_owned).collect()
    }
}

fn suite(is_done: bool, runs: usize) -> Value {
    json!({
        "status": if is_done { "completed" } else { "in_progress" },
        "conclusion": is_done.then_some("success"),
        "latest_check_runs_count": runs,
        "app": { "slug": "github-actions" },
    })
}

fn run(id: usize, name: &str, result: Option<&str>) -> Value {
    json!({
        "id": id, "name": name,
        "status": if result.is_some() { "completed" } else { "in_progress" },
        "conclusion": result,
        "html_url": format!("https://github.com/ada/app/runs/{id}"),
        "completed_at": result.map(|_| Utc::now() - Duration::from_secs(125)),
        "app": { "slug": "github-actions" },
    })
}

fn commit(digit: &str) -> String {
    format!("ada/app@{}", digit.repeat(40))
}

/// How far the checks are that these three lists say.
fn state_of(suites: Value, runs: Value, statuses: Value) -> State {
    fn list<T: DeserializeOwned>(list: Value) -> Vec<T> {
        serde_json::from_value(list).unwrap()
    }
    state(list(suites), list(runs), list(statuses))
}

fn done(state: State) -> Seen {
    match state {
        State::Done(seen) => seen,
        other => panic!("not done: {other:?}"),
    }
}

fn open(state: State) -> String {
    match state {
        State::Open(open) => open,
        other => panic!("not open: {other:?}"),
    }
}

#[test]
fn checks_are_done_when_no_list_has_an_open_one() {
    let runs = json!([
        run(1, "Build", Some("success")),
        run(2, "Docs", Some("skipped")),
        run(3, "Lint\u{7}\nall", Some("failure")),
    ]);
    let status = |state: &str| json!([{ "context": "deploy", "state": state, "target_url": null }]);
    let seen = done(state_of(
        json!([suite(true, 3)]),
        runs.clone(),
        status("success"),
    ));
    assert_eq!(seen.how, "3 of 4 checks have passed");
    assert_eq!(
        seen.more,
        "The last one was done 2 min 5 s ago.\nfailure: Lintall (https://github.com/ada/app/runs/3)"
    );
    assert_eq!(
        open(state_of(json!([suite(true, 3)]), runs, status("pending"))),
        "3 of 4 checks are done; not done: deploy\n\
         failure: Lintall (https://github.com/ada/app/runs/3)"
    );
}

/// The later jobs of a workflow have no runs yet when the first ones are done, and a
/// workflow that somebody runs again has the old ones for a moment.
#[test]
fn a_workflow_that_goes_on_is_open_whatever_its_runs_say() {
    let runs = json!([run(1, "Build", Some("success"))]);
    let said = open(state_of(json!([suite(false, 1)]), runs.clone(), json!([])));
    assert_eq!(said, "1 of 1 checks are done; a workflow goes on\n");
    // It has just been queued.
    assert!(matches!(
        state_of(json!([suite(false, 0)]), json!([]), json!([])),
        State::Open(_)
    ));
    // Many apps open a suite for every commit and never use it.
    let mut unused = suite(false, 0);
    unused["status"] = "queued".into();
    unused["app"]["slug"] = "some-app".into();
    let suites = json!([unused, suite(true, 1)]);
    done(state_of(suites, runs, json!([])));
    let nothing = state_of(json!([unused]), json!([]), json!([]));
    assert_eq!(nothing, State::None);
}

#[test]
fn a_cancelled_run_counts_unless_a_later_one_took_its_place() {
    let cancelled = run(1, "Build", Some("cancelled"));
    let suites = || json!([suite(true, 1), suite(true, 1)]);
    let alone = done(state_of(suites(), json!([cancelled]), json!([])));
    assert_eq!(alone.how, "0 of 1 checks have passed");
    assert!(alone.more.contains("\ncancelled: Build ("), "{alone:?}");

    let again = json!([cancelled, run(2, "Build", Some("success"))]);
    let seen = done(state_of(suites(), again, json!([])));
    assert_eq!(seen.how, "1 of 1 checks have passed");
    // It can have been the job of another workflow.
    let named = "\nnot counted, because a later one has the same name: cancelled: Build";
    assert!(seen.more.ends_with(named), "{seen:?}");
    let starts_again = json!([cancelled, run(2, "Build", None)]);
    let said = open(state_of(suites(), starts_again, json!([])));
    assert!(said.starts_with("0 of 1 checks are done; not done: Build"));
    let mut of_another_app = run(2, "Build", Some("success"));
    of_another_app["app"]["slug"] = "some-app".into();
    let both = json!([cancelled, of_another_app]);
    let seen = done(state_of(suites(), both, json!([])));
    assert_eq!(seen.how, "1 of 2 checks have passed");
}

#[test]
fn a_workflow_that_could_not_start_is_no_success() {
    let mut broken = suite(true, 0);
    broken["conclusion"] = "startup_failure".into();
    let runs = json!([run(1, "Build", Some("success"))]);
    let seen = done(state_of(json!([broken, suite(true, 1)]), runs, json!([])));
    assert_eq!(seen.how, "1 of 2 checks have passed");
    let line = "startup_failure: a workflow of which no job has started";
    assert!(seen.more.ends_with(line), "{seen:?}");
}

/// A newer commit can cancel a workflow that still waits for its turn.
#[test]
fn a_workflow_that_was_cancelled_before_its_first_job_is_no_success() {
    let ended = |result: &str| {
        let mut suite = suite(true, 0);
        suite["conclusion"] = result.into();
        suite
    };
    for result in ["cancelled", "timed_out", "stale", "action_required"] {
        let alone = done(state_of(json!([ended(result)]), json!([]), json!([])));
        assert_eq!(alone.how, "0 of 1 checks have passed");
        let line = format!("{result}: a workflow of which no job has started");
        assert_eq!(alone.more, line);

        let runs = json!([run(1, "Lint", Some("success"))]);
        let beside = state_of(json!([ended(result), suite(true, 1)]), runs, json!([]));
        let beside = done(beside);
        assert_eq!(beside.how, "1 of 2 checks have passed");
        assert!(beside.more.ends_with(&line), "{beside:?}");
    }
    // All its jobs were skipped, or it is of an app that never used it.
    let mut unused = ended("stale");
    unused["app"]["slug"] = "some-app".into();
    let suites = json!([ended("skipped"), unused]);
    assert_eq!(state_of(suites, json!([]), json!([])), State::None);
}

#[test]
fn a_long_list_is_cut() {
    let runs: Vec<_> = (0..25).map(|id| run(id, &"x".repeat(500), None)).collect();
    let said = open(state_of(json!([]), runs.into(), json!([])));
    assert!(said.contains(", and 5 more\n"), "{said}");
    assert!(said.len() < 2_200, "{}", said.len());
}

#[tokio::test]
async fn a_question_never_comes_sooner_than_it_may_however_many_wait() {
    let _programs = process_env_guard_async().await;
    let folder = tempfile::tempdir().unwrap();
    let gh = Gh::in_folder(folder.path());
    gh.has(&[("Build", None)]);
    let checks = gh.checks();
    let begun = Instant::now();
    let chats = (0..20).map(|chat| {
        // Some write the name in another way.
        let commit = match chat % 2 {
            0 => commit("a"),
            _ => commit("a").replace("ada", "Ada"),
        };
        let mut chat = CommitChecks::new(&checks, &commit).unwrap();
        tokio::spawn(async move {
            for _ in 0..3 {
                assert_eq!(chat.look().await, Ok(None));
            }
        })
    });
    for chat in chats.collect::<Vec<_>>() {
        chat.await.unwrap();
    }
    // Three lists each time.
    let questions = gh.asked().len() / 3;
    let may = 1 + (begun.elapsed().as_secs_f64() / ASK_EVERY.as_secs_f64()) as usize;
    assert!((3..=may).contains(&questions), "{questions} of {may}");

    // Another commit does not wait for this one.
    let mut other = CommitChecks::new(&checks, &commit("b")).unwrap();
    let before = gh.asked().len();
    other.look().await.unwrap();
    let asked = &gh.asked()[before..];
    let lists = ["check-suites", "check-runs", "status"];
    let path = format!("/repos/{}/", commit("b").replace('@', "/commits/"));
    let expected = lists.map(|list| format!("{path}{list}?per_page=100&page=1"));
    assert_eq!(asked, expected);
}

/// Somebody starts the checks again and waits. The answer from before that is too old, also
/// while nobody may ask yet, and also if whoever asked did not wait for the answer.
#[tokio::test]
async fn an_answer_from_before_the_call_does_not_count() {
    let _programs = process_env_guard_async().await;
    let folder = tempfile::tempdir().unwrap();
    let gh = Gh::in_folder(folder.path());
    gh.has(&[("Build", Some("failure"))]);
    let checks = gh.checks();
    let mut chat = CommitChecks::new(&checks, &commit("a")).unwrap();
    let seen = chat.look().await.unwrap().unwrap();
    assert_eq!(seen.how, "0 of 1 checks have passed");
    let begun = Instant::now();
    gh.has(&[("Build", None)]);
    assert_eq!(chat.look().await, Ok(None));
    assert!(begun.elapsed() > ASK_EVERY / 2);
    assert!(chat.last().contains("not done: Build"), "{}", chat.last());

    let begun = Instant::now();
    sleep_until(begun + ASK_EVERY).await;
    let _ = timeout(Duration::from_millis(1), chat.look()).await;
    gh.has(&[("Build", Some("success"))]);
    let seen = chat.look().await.unwrap().unwrap();
    assert_eq!(seen.how, "1 of 1 checks have passed");
}

#[tokio::test]
async fn a_commit_without_checks_is_not_waited_for_until_the_limit() {
    let _programs = process_env_guard_async().await;
    let folder = tempfile::tempdir().unwrap();
    let gh = Gh::in_folder(folder.path());
    let mut chat = CommitChecks::new(&gh.checks(), &commit("a")).unwrap();
    assert_eq!(chat.look().await, Ok(None));
    assert_eq!(chat.last(), "The commit has no checks so far.");
    // They come a moment after the push.
    chat.none = NONE_AFTER - 1;
    gh.has(&[("Build", None)]);
    assert_eq!(chat.look().await, Ok(None));
    assert_eq!(chat.none, 0);
    gh.has(&[]);
    chat.none = NONE_AFTER - 1;
    let seen = chat.look().await.unwrap().unwrap();
    assert_eq!(seen, Seen::gone("the commit has no checks"));
}

#[tokio::test]
async fn a_long_list_is_read_to_its_end() {
    let _programs = process_env_guard_async().await;
    let folder = tempfile::tempdir().unwrap();
    let gh = Gh::in_folder(folder.path());
    let runs = |ids: std::ops::Range<usize>, result| {
        let runs = ids.map(|id| run(id, &format!("job {id}"), result));
        json!({ "check_runs": runs.collect::<Vec<_>>() })
    };
    gh.says("check-runs-1", "200 OK", &runs(0..100, Some("success")));
    gh.says("check-runs-2", "200 OK", &runs(100..101, None));
    let mut chat = CommitChecks::new(&gh.checks(), &commit("a")).unwrap();
    assert_eq!(chat.look().await, Ok(None));
    assert_eq!(
        chat.last(),
        "100 of 101 checks are done; not done: job 100\n"
    );
}

#[tokio::test]
async fn whoever_cannot_ask_says_why_and_a_refusal_is_respected() {
    let _programs = process_env_guard_async().await;
    let folder = tempfile::tempdir().unwrap();
    let none = Arc::new(Checks::of(folder.path().join("gh")));
    let mut chat = CommitChecks::new(&none, &commit("a")).unwrap();
    let error = chat.look().await.unwrap_err();
    assert!(
        error.contains("is `gh` installed and logged in?"),
        "{error}"
    );

    let gh = Gh::in_folder(folder.path());
    let checks = gh.checks();
    let unknown = json!({ "message": "No commit found" });
    gh.says("check-suites", "422 Unprocessable Entity", &unknown);
    let mut chat = CommitChecks::new(&checks, &commit("a")).unwrap();
    let error = chat.look().await.unwrap_err();
    assert!(error.contains("Is it pushed?"), "{error}");

    let refusal = "403 Forbidden\r\nRetry-After: 90";
    gh.says("check-suites", refusal, &json!({}));
    let mut other = CommitChecks::new(&checks, &commit("b")).unwrap();
    let error = other.look().await.unwrap_err();
    assert_eq!(error, "GitHub refused to answer: 403 Forbidden");
    let asked = gh.asked().len();
    let mut third = CommitChecks::new(&checks, &commit("c")).unwrap();
    let error = third.look().await.unwrap_err();
    assert!(error.contains("for another 1 min "), "{error}");
    assert_eq!(gh.asked().len(), asked, "nobody asks meanwhile");
}

#[test]
fn a_pause_is_as_long_as_github_says_within_reason() {
    let headers = |pairs: &[(&'static str, String)]| {
        let pairs = pairs.iter().map(|(name, value)| {
            let name = axum::http::HeaderName::from_static(name);
            (name, value.parse().unwrap())
        });
        pause(&pairs.collect::<HeaderMap>()).map(|pause| pause.as_secs())
    };
    let reset = |left: i64| {
        (
            "x-ratelimit-reset",
            (Utc::now().timestamp() + left).to_string(),
        )
    };
    let remaining = |count: u32| ("x-ratelimit-remaining", count.to_string());
    assert_eq!(headers(&[]), None);
    assert_eq!(headers(&[remaining(7), reset(900)]), None);
    let pause = headers(&[remaining(0), reset(900)]).unwrap();
    assert!((890..=900).contains(&pause), "{pause}");
    assert_eq!(headers(&[remaining(0), reset(-5)]), Some(60));
    assert_eq!(headers(&[("retry-after", "86400".into())]), Some(3_600));
}

#[tokio::test]
async fn a_commit_is_found_in_the_folder_and_does_not_move() {
    let _programs = process_env_guard_async().await;
    let folder = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let mut git = Command::new("git");
        git.arg("-C").arg(folder.path()).args(args);
        let done = git.output().unwrap();
        assert!(done.status.success(), "{args:?}");
        String::from_utf8(done.stdout).unwrap().trim().to_owned()
    };
    let find = async |target: Option<&str>| Commit::find(target, folder.path()).await;
    git(&["init", "--quiet", "--initial-branch=main"]);
    let error = find(None).await.unwrap_err();
    assert!(error.contains("no repository on GitHub"), "{error}");

    git(&["remote", "add", "origin", "git@github.com:Ada/app.git"]);
    let person = ["-c", "user.name=a", "-c", "user.email=a@b.test"];
    let commit = ["commit", "--quiet", "--allow-empty", "-m", "one"];
    git(&[&person[..], &["-c", "commit.gpgsign=false"], &commit].concat());
    let sha = git(&["rev-parse", "HEAD"]);
    for name in [
        None,
        Some("HEAD"),
        Some("main"),
        Some(&sha[..8]),
        Some(&sha),
    ] {
        let found = find(name).await.unwrap();
        assert_eq!(found.to_string(), format!("Ada/app@{sha}"), "{name:?}");
    }
    // One that only GitHub has.
    let merge = "b".repeat(40);
    let found = find(Some(&merge)).await.unwrap();
    assert_eq!(found.to_string(), format!("Ada/app@{merge}"));
    let other = format!("eve/lib@{merge}");
    assert_eq!(find(Some(&other)).await.unwrap().to_string(), other);

    let error = find(Some("no-such-branch")).await.unwrap_err();
    assert_eq!(error, "this folder has no commit no-such-branch");
    for unclear in [
        "eve/lib@main",
        "eve/lib/x@main",
        "--all",
        "HEAD@{1}",
        &format!("../x@{merge}"),
        &format!("a/b?c@{merge}"),
    ] {
        let error = find(Some(unclear)).await.unwrap_err();
        assert!(error.contains("full hash"), "{unclear}: {error}");
    }
}
