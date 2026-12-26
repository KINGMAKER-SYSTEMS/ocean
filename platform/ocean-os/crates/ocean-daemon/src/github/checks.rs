//! The checks of a commit, for chats that wait for them.
//!
//! Only `gh` is asked, with the login that the owner gave to it, and never faster than
//! every [`ASK_EVERY`] for one commit, however many chats wait for that. GitHub has no one
//! word for "all are done", and three lists say it together:
//!
//! - The check runs, one per job. A workflow makes the runs of its later jobs only when the
//!   earlier ones are done, so for a moment all runs can be over and the workflow is not.
//! - The check suites, one per workflow. A suite is over when its workflow is, and opens
//!   again when somebody runs that again. Some apps open one and never use it.
//! - The statuses, which older services still send.

use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
    str::FromStr,
    sync::Arc,
    time::Duration,
};

use axum::http::{HeaderMap, StatusCode};
use chrono::{DateTime, Utc};
use ocean_runtime::jobs::{text, wait::Seen};
use ocean_spawn::folder::look_in_time;
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::Value;
use tokio::{
    sync::Mutex,
    time::{sleep_until, timeout, Instant},
};

use super::{
    gh, git_prints, resolve_workspace_remote, valid_full_sha, valid_owner, valid_repo,
    REMOTE_TIMEOUT, TOTAL_TIMEOUT,
};

/// The least time between two questions about one commit.
pub(crate) const ASK_EVERY: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 30 });
/// A commit has no checks at first. When it had none in this many looks in a row, none come.
const NONE_AFTER: u32 = 10;
/// The most of each list that is read.
const PAGES: usize = 10;
const PER_PAGE: usize = 100;
/// How long nobody asks once GitHub has refused because it was asked too often.
const PAUSES: [Duration; 2] = [Duration::from_secs(60), Duration::from_secs(60 * 60)];
/// The most checks that a chat reads of by name, and how much of a name.
const NAMED: usize = 20;
const NAME_BYTES: usize = 100;

/// A commit of a repository on GitHub, written as `owner/repo@hash`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Commit {
    /// With its owner.
    repo: String,
    sha: String,
}

impl fmt::Display for Commit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.repo, self.sha)
    }
}

impl FromStr for Commit {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let commit = || {
            let (repo, sha) = text.split_once('@')?;
            let (owner, name) = repo.split_once('/')?;
            let is_commit = valid_owner(owner) && valid_repo(name) && valid_full_sha(sha);
            is_commit.then(|| Self {
                repo: repo.into(),
                sha: sha.to_ascii_lowercase(),
            })
        };
        commit().ok_or_else(|| {
            "'target' must be a commit of the repository in this folder, or owner/repo@ and the \
             full hash of a commit"
                .into()
        })
    }
}

impl Commit {
    /// The commit that `target` means in this folder. Its hash is taken now, because a
    /// branch moves.
    pub(crate) async fn find(target: Option<&str>, folder: &Path) -> Result<Self, String> {
        let name = target.unwrap_or("HEAD");
        if name.contains('@') || name.starts_with('-') {
            return name.parse();
        }
        let there = look_in_time(folder).await;
        there.map_err(|silent| silent.to_string())?;
        let repo = resolve_workspace_remote(folder.to_owned(), REMOTE_TIMEOUT).await;
        let repo = repo.map_err(|_| {
            "the `origin` of this folder is no repository on GitHub. Name the commit as \
             owner/repo@hash"
        })?;
        let sha = if valid_full_sha(name) {
            name.to_ascii_lowercase()
        } else {
            let commit = format!("{name}^{{commit}}");
            let asked = ["rev-parse", "--verify", "--quiet", &commit];
            let sha = git_prints(folder, &asked, REMOTE_TIMEOUT).await;
            let sha = sha.map_err(|_| format!("this folder has no commit {name}"))?;
            sha.trim().to_owned()
        };
        format!("{}/{}@{sha}", repo.owner, repo.repo).parse()
    }
}

/// Asks GitHub for all chats together.
pub(crate) struct Checks {
    program: PathBuf,
    /// By the commit in small letters, because GitHub takes a name in any.
    commits: Mutex<HashMap<String, Arc<Mutex<Asked>>>>,
    /// GitHub has refused, and is not asked before this.
    pause: Mutex<Option<Instant>>,
}

/// What was last asked about a commit.
#[derive(Default)]
struct Asked {
    at: Option<Instant>,
    /// `None` when whoever asked did not wait for the answer.
    answer: Option<Result<State, String>>,
}

/// How far the checks of a commit are.
#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    None,
    /// Some are not done. The text says which.
    Open(String),
    Done(Seen),
}

impl Checks {
    /// `program` is `gh`, or what stands in for it.
    pub(crate) fn of(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            commits: Mutex::default(),
            pause: Mutex::default(),
        }
    }

    async fn asked(&self, commit: &Commit) -> Arc<Mutex<Asked>> {
        let mut commits = self.commits.lock().await;
        commits.retain(|_, asked| {
            let is_recent = |at: Instant| at.elapsed() < ASK_EVERY;
            let has_rested = asked
                .try_lock()
                .is_ok_and(|asked| !asked.at.is_some_and(is_recent));
            Arc::strong_count(asked) > 1 || !has_rested
        });
        let commit = commit.to_string().to_ascii_lowercase();
        commits.entry(commit).or_default().clone()
    }

    /// How far they are now, and not how far they were before the call: somebody may just
    /// have started them again. So this can take [`ASK_EVERY`]. Whoever asks meanwhile gets
    /// the same answer.
    async fn state(&self, commit: &Commit) -> Result<State, String> {
        let begun = Instant::now();
        let asked = self.asked(commit).await;
        let mut asked = asked.lock().await;
        if let Some(at) = asked.at {
            if let Some(answer) = asked.answer.as_ref().filter(|_| at >= begun) {
                return answer.clone();
            }
            sleep_until(at + ASK_EVERY).await;
        }
        if let Some(until) = *self.pause.lock().await {
            let left = until.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                let left = text::duration(left);
                return Err(format!(
                    "GitHub was asked too often and is not asked for another {left}"
                ));
            }
        }
        *asked = Asked {
            at: Some(Instant::now()),
            answer: None,
        };
        let answer = timeout(TOTAL_TIMEOUT, self.ask(commit)).await;
        let answer = answer.unwrap_or_else(|_| Err("GitHub did not answer in time".into()));
        asked.answer = Some(answer.clone());
        answer
    }

    async fn ask(&self, commit: &Commit) -> Result<State, String> {
        // First, because the other lists then have all that a finished suite has.
        let suites = self.list(commit, "check-suites", "check_suites").await?;
        let runs = self.list(commit, "check-runs", "check_runs").await?;
        let statuses = self.list(commit, "status", "statuses").await?;
        Ok(state(suites, runs, statuses))
    }

    /// One of the lists of a commit, which its answer has under `name`.
    async fn list<T: DeserializeOwned>(
        &self,
        commit: &Commit,
        what: &str,
        name: &str,
    ) -> Result<Vec<T>, String> {
        let path = format!("/repos/{}/commits/{}/{what}", commit.repo, commit.sha);
        let mut all = Vec::new();
        for page in 1..=PAGES {
            let query = [("per_page", PER_PAGE), ("page", page)];
            let query = query.map(|(name, number)| (name, number.to_string()));
            let answer = gh::get(&self.program, &path, &query).await;
            let (status, headers, body) =
                answer.map_err(|error| error.surface_message.to_owned())?;
            if !status.is_success() {
                return Err(self.refused(commit, status, &headers).await);
            }
            let part = serde_json::from_slice(&body).and_then(|mut answer: Value| {
                let part = answer.get_mut(name).map(Value::take);
                serde_json::from_value::<Vec<T>>(part.unwrap_or_default())
            });
            let part = part.map_err(|_| "GitHub's answer could not be read")?;
            let is_last = part.len() < PER_PAGE;
            all.extend(part);
            if is_last {
                break;
            }
        }
        Ok(all)
    }

    async fn refused(&self, commit: &Commit, status: StatusCode, headers: &HeaderMap) -> String {
        if let Some(pause) = pause(headers) {
            *self.pause.lock().await = Some(Instant::now() + pause);
        }
        match status {
            StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY => format!(
                "GitHub knows no commit {commit} that the login of `gh` can see. Is it pushed?"
            ),
            status => format!("GitHub refused to answer: {status}"),
        }
    }
}

/// How long GitHub wants to be left alone, if it says so.
fn pause(headers: &HeaderMap) -> Option<Duration> {
    let number = |name: &str| headers.get(name)?.to_str().ok()?.parse::<i64>().ok();
    let seconds = number("retry-after").or_else(|| {
        let is_spent = number("x-ratelimit-remaining") == Some(0);
        let reset = number("x-ratelimit-reset").filter(|_| is_spent)?;
        Some(reset - Utc::now().timestamp())
    })?;
    let [shortest, longest] = PAUSES;
    let pause = Duration::from_secs(seconds.try_into().unwrap_or(0));
    Some(pause.clamp(shortest, longest))
}

#[derive(Deserialize)]
struct Suite {
    status: Option<String>,
    conclusion: Option<String>,
    #[serde(default)]
    latest_check_runs_count: u64,
    app: Option<App>,
}

#[derive(Deserialize)]
struct Run {
    id: u64,
    name: String,
    status: String,
    conclusion: Option<String>,
    html_url: Option<String>,
    completed_at: Option<DateTime<Utc>>,
    app: Option<App>,
}

#[derive(PartialEq, Deserialize)]
struct App {
    slug: Option<String>,
}

#[derive(Deserialize)]
struct Status {
    context: String,
    state: String,
    target_url: Option<String>,
    updated_at: Option<DateTime<Utc>>,
}

struct Check {
    name: String,
    url: Option<String>,
    /// `None` while it is not done.
    result: Option<String>,
    ended: Option<DateTime<Utc>>,
}

impl Check {
    fn has_passed(&self) -> bool {
        let result = self.result.as_deref();
        matches!(result, Some("success" | "neutral" | "skipped"))
    }

    fn name(&self) -> String {
        short(&self.name)
    }
}

/// Whoever can start a check gives it its name, so it stays one short line.
fn short(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    text::start(&name, NAME_BYTES).to_owned()
}

/// Whether a later run seems to have taken the place of this one, which was cancelled. It
/// can also be one of another workflow with the same name: GitHub does not say.
fn is_replaced(run: &Run, runs: &[Run]) -> bool {
    let is_later = |other: &Run| other.id > run.id && other.name == run.name;
    run.conclusion.as_deref() == Some("cancelled")
        && runs
            .iter()
            .any(|other| is_later(other) && other.app == run.app)
}

fn state(suites: Vec<Suite>, runs: Vec<Run>, statuses: Vec<Status>) -> State {
    let (replaced, counted): (Vec<_>, Vec<_>) =
        runs.iter().partition(|run| is_replaced(run, &runs));
    let mut checks: Vec<_> = counted
        .into_iter()
        .map(|run| Check {
            name: run.name.clone(),
            url: run.html_url.clone(),
            result: (run.status == "completed")
                .then(|| run.conclusion.clone().unwrap_or("unknown".into())),
            ended: run.completed_at,
        })
        .collect();
    checks.extend(statuses.into_iter().map(|status| {
        let is_done = status.state != "pending";
        Check {
            name: status.context,
            url: status.target_url,
            ended: status.updated_at.filter(|_| is_done),
            result: is_done.then_some(status.state),
        }
    }));
    let mut is_open = false;
    for suite in suites {
        let app = suite.app.and_then(|app| app.slug);
        // Only GitHub Actions opens none that it does not use.
        let is_used = app.as_deref() == Some("github-actions");
        let has_runs = suite.latest_check_runs_count > 0;
        if suite.status.as_deref() != Some("completed") {
            is_open |= has_runs || is_used;
            continue;
        }
        // Its file has a mistake, a person has to allow it first, or it was cancelled while
        // it waited for another one.
        let no_job = Check {
            name: "a workflow of which no job has started".into(),
            url: None,
            result: suite.conclusion,
            ended: None,
        };
        if !has_runs && is_used && no_job.result.is_some() && !no_job.has_passed() {
            checks.push(no_job);
        }
    }

    let total = checks.len();
    let mut bad: Vec<_> = checks
        .iter()
        .filter(|check| check.result.is_some() && !check.has_passed())
        .map(|check| {
            let result = check.result.as_deref().unwrap_or_default();
            let url = check.url.iter().map(|url| format!(" ({url})"));
            format!("{result}: {}{}", check.name(), url.collect::<String>())
        })
        .collect();
    bad.extend(replaced.iter().map(|run| {
        let name = short(&run.name);
        format!("not counted, because a later one has the same name: cancelled: {name}")
    }));
    let bad = some_of(&bad, "\n");
    let open = checks.iter().filter(|check| check.result.is_none());
    let open: Vec<_> = open.map(Check::name).collect();
    if !open.is_empty() || is_open {
        let done = total - open.len();
        let open = match open.is_empty() {
            true => "a workflow goes on".into(),
            false => format!("not done: {}", some_of(&open, ", ")),
        };
        return State::Open(format!("{done} of {total} checks are done; {open}\n{bad}"));
    }
    if checks.is_empty() {
        return State::None;
    }
    let passed = checks.iter().filter(|check| check.has_passed()).count();
    let last = checks.iter().filter_map(|check| check.ended).max();
    // Somebody who has just started them again sees that these are the old ones.
    let last = last.map_or(String::new(), |last| {
        let ago = (Utc::now() - last).to_std().unwrap_or_default();
        format!("The last one was done {} ago.\n", text::duration(ago))
    });
    State::Done(Seen::happened(
        format!("{passed} of {total} checks have passed"),
        format!("{last}{bad}"),
    ))
}

fn some_of(names: &[String], between: &str) -> String {
    let mut text = names[..names.len().min(NAMED)].join(between);
    if names.len() > NAMED {
        text.push_str(&format!("{between}and {} more", names.len() - NAMED));
    }
    text
}

/// A chat that waits for the checks of one commit.
pub(crate) struct CommitChecks {
    checks: Arc<Checks>,
    commit: Commit,
    /// How many looks in a row found none.
    none: u32,
    last: String,
}

impl CommitChecks {
    /// `commit` as [`Commit::find`] gave it.
    pub(crate) fn new(checks: &Arc<Checks>, commit: &str) -> Result<Self, String> {
        Ok(Self {
            checks: Arc::clone(checks),
            commit: commit.parse()?,
            none: 0,
            last: String::new(),
        })
    }

    /// Whether all are done. An error says why nobody can tell now.
    pub(crate) async fn look(&mut self) -> Result<Option<Seen>, String> {
        let state = self.checks.state(&self.commit).await?;
        self.none = match state {
            State::None => self.none + 1,
            _ => 0,
        };
        self.last = match state {
            State::Done(seen) => return Ok(Some(seen)),
            State::Open(open) => open,
            State::None if self.none >= NONE_AFTER => {
                return Ok(Some(Seen::gone("the commit has no checks")));
            }
            State::None => "The commit has no checks so far.".into(),
        };
        Ok(None)
    }

    /// Why it has not happened yet.
    pub(crate) fn last(&self) -> &str {
        &self.last
    }
}

#[cfg(all(test, unix))]
pub(crate) mod tests;
