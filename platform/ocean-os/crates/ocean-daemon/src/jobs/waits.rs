//! What a chat waits for without a command: the end of a job, a line, a file or a time.
//!
//! `ocean_runtime::jobs::wait` looks whether it has happened. Here is how long that goes
//! on, and who hears of it:
//!
//! - A chat that Ocean wakes ends its turn. What it waits for is a job in the background
//!   from the start, with the same rows, limits and ways to stop it, and a wake follows.
//!   No program runs for it: one task of this daemon looks once a second. The next daemon
//!   goes on with it, and looks before it asks for the time.
//! - A chat that nobody wakes must not end its turn for a wait. So the call holds it, for
//!   [`HOLDS`] at the most, and nothing is saved. That is a chat in Zed, and one that was
//!   woken too often in a row.
//! - Nobody else has the tool. A program takes the end of a turn for the end of the work,
//!   a helper has a time limit, and nobody listens to a call that says nothing.
//! - The end of a job reaches its chat by itself. A wait for one only says when that takes
//!   too long, and is forgotten when the job has ended.

use std::{future::pending, path::Path, sync::Arc, thread, time::Duration};

use chrono::Utc;
use ocean_agent::AgentRuntime;
use ocean_core::RequestId;
use ocean_runtime::{
    jobs::{
        text,
        wait::{Searched, Seen, Watch, What, HOLDS, LONGEST},
        Folder, JobHost, Wait,
    },
    types::GoesOn,
    AgentToolResult,
};
use ocean_store::{Job, JobEnd, JobState, SessionMessage, SessionMessageState};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::{
    runtime::Handle,
    select,
    task::spawn_blocking,
    time::{sleep, Instant},
};
use tokio_util::sync::CancellationToken;

use super::{
    lock, milliseconds, number_of, stop_command, unreadable, Jobs, Place, Running, StoreResult,
    TurnJobs, Whose, COMMAND_BYTES,
};
use crate::wakes::MOST_IN_A_ROW;

const LOOK_EVERY: Duration = Duration::from_secs(1);
/// The clock goes on while the computer sleeps, and a timer does not.
const LOOK_AT_CLOCK_EVERY: Duration = Duration::from_secs(30);
/// How long a look may take once the time is over.
const LAST_LOOK: Duration = Duration::from_secs(5);

/// The `wait` of a job.
#[derive(Serialize, Deserialize)]
struct Saved {
    #[serde(flatten)]
    wait: Wait,
    until_ms: i64,
    #[serde(default)]
    searched: Vec<Searched>,
}

/// The same for people. `null` for a command.
pub(crate) fn shown(job: &Job) -> Value {
    let saved = job.wait.as_deref();
    let saved = saved.and_then(|saved| serde_json::from_str::<Saved>(saved).ok());
    saved.map_or(Value::Null, |Saved { wait, until_ms, .. }| {
        json!({
            "what": wait.what,
            "target": wait.target,
            "pattern": wait.pattern,
            "until_ms": until_ms,
        })
    })
}

enum Outcome {
    Seen(Seen),
    /// The job that it was about has ended.
    JobEnded,
    TimeIsOver,
}

/// A job that a wait is about.
struct Awaited {
    id: RequestId,
    folder: Folder,
    /// `None` when it has ended.
    ended: Option<CancellationToken>,
}

impl Awaited {
    fn is_over(this: Option<&Self>) -> bool {
        this.is_some_and(|job| {
            let ended = job.ended.as_ref();
            ended.is_none_or(CancellationToken::is_cancelled)
        })
    }
}

/// Look once, on a thread that a dead disk may keep.
async fn look(mut watch: Watch) -> (Watch, Result<Option<Seen>, String>) {
    let looked = spawn_blocking(move || {
        let seen = watch.look();
        (watch, seen)
    });
    match looked.await {
        Ok(looked) => looked,
        // The daemon ends.
        Err(_) => pending().await,
    }
}

/// Wait until it has happened, can no longer happen or `until_ms` is over.
async fn outcome(mut watch: Watch, what: What, job: Option<Awaited>, until_ms: i64) -> Outcome {
    let left = || milliseconds(until_ms - Utc::now().timestamp_millis());
    let every = match what {
        What::Line | What::File => LOOK_EVERY,
        What::Job | What::Time => LOOK_AT_CLOCK_EVERY,
    };
    let mut over_since = None;
    loop {
        // Asked before the look, so that the last one has all that the job printed.
        let is_over = Awaited::is_over(job.as_ref());
        let mut looking = Box::pin(look(watch));
        let looked = loop {
            select! {
                biased;
                looked = &mut looking => break looked,
                () = sleep(LAST_LOOK) => {}
            }
            // The time counts also while a disk does not answer.
            if left().is_zero()
                && over_since.get_or_insert_with(Instant::now).elapsed() >= LAST_LOOK
            {
                return Outcome::TimeIsOver;
            }
        };
        watch = looked.0;
        if let Ok(Some(seen)) = looked.1 {
            return Outcome::Seen(seen);
        }
        if is_over {
            return Outcome::JobEnded;
        }
        let left = left();
        if left.is_zero() {
            return Outcome::TimeIsOver;
        }
        let ended = job.as_ref().and_then(|job| job.ended.as_ref());
        let ended = async {
            match ended {
                Some(ended) => ended.cancelled().await,
                None => pending().await,
            }
        };
        select! {
            () = ended => {}
            () = sleep(left.min(every)) => {}
        }
    }
}

/// What the end of a wait says, and how the message of its job ends.
fn end(
    wait: &Wait,
    outcome: Outcome,
) -> (String, String, SessionMessageState, Option<&'static str>) {
    use SessionMessageState::{Done, Failed};
    let limit = || text::duration(wait.limit());
    match (outcome, wait.what) {
        (Outcome::Seen(Seen { is_gone, how, more }), _) => match is_gone {
            true => (how, more, Failed, Some("gone")),
            false => (how, more, Done, None),
        },
        (Outcome::JobEnded, What::Job) => ("it has ended".into(), String::new(), Done, None),
        (Outcome::JobEnded, _) => {
            let how = "the job has ended without such a line".into();
            (how, String::new(), Failed, Some("gone"))
        }
        (Outcome::TimeIsOver, What::Time) => ("the time is over".into(), String::new(), Done, None),
        (Outcome::TimeIsOver, _) => {
            let how = format!("it has not happened within {}", limit());
            (how, String::new(), Failed, Some(SessionMessage::DEADLINE))
        }
    }
}

/// Saved, and nobody has been told yet. A call that is dropped now ends it, but not when
/// Ocean stops: the next one goes on with it and tells the chat.
struct Untold {
    jobs: Arc<Jobs>,
    running: Option<Arc<Running>>,
}

impl Drop for Untold {
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            if !self.jobs.shutdown.is_cancelled() {
                stop_command(&running);
            }
        }
    }
}

impl Jobs {
    /// Save a wait as a job in the background, and see to it.
    fn begin_wait(
        self: &Arc<Self>,
        mut job: Job,
        saved: Saved,
        watch: Watch,
        awaited: Option<Awaited>,
    ) -> Result<Untold, String> {
        const NOT_SAVED: &str = "Ocean could not save this wait";
        let place = self.place.as_ref().ok_or(NOT_SAVED)?;
        job.wait = Some(serde_json::to_string(&saved).map_err(|error| error.to_string())?);
        job.number = self.number(&job)?.ok_or(NOT_SAVED)?;
        let detached = lock(&self.store).detach_job(job.id);
        let is_stopped = detached.map_err(|error| {
            tracing::warn!(%error, "a wait could not be saved");
            let _ = lock(&self.store).delete_job(job.id);
            NOT_SAVED
        })?;
        job.background = true;
        let running = self.see_to_wait(place, job, saved, watch, awaited);
        if is_stopped {
            stop_command(&running);
        }
        Ok(Untold {
            jobs: Arc::clone(self),
            running: Some(running),
        })
    }

    /// Go on with a wait of an earlier daemon.
    pub(super) fn adopt_wait(
        self: &Arc<Self>,
        place: &Place,
        job: Job,
        runtime: &AgentRuntime,
    ) -> StoreResult<()> {
        let is_chat_gone = matches!(
            runtime.has_tool_result(job.session, &job.call, job.started_ms),
            Ok(None)
        );
        if is_chat_gone || !job.background {
            // Nobody waits any more, or it never began.
            return lock(&self.store).forget_job(job.id);
        }
        let message = lock(&self.store).get(job.id)?;
        let is_stopped = message.is_some_and(|message| message.cancel_ms.is_some());
        let saved = job.wait.as_deref().unwrap_or_default();
        let saved = serde_json::from_str::<Saved>(saved).map_err(|error| error.to_string());
        let resumed = saved.and_then(|saved| {
            let awaited = match saved.wait.job() {
                Some(number) => lock(&self.store).job(number),
                None => Ok(None),
            };
            let awaited = awaited.map_err(|error| error.to_string())?;
            let awaited = awaited.map(|job| self.awaited(place, &job));
            let folder = awaited.as_ref().map(|job| job.folder.clone());
            let watch = Watch::new(saved.wait.clone(), folder, saved.searched.clone())?;
            Ok((saved, watch, awaited))
        });
        match resumed {
            Ok((saved, watch, awaited)) => {
                let running = self.see_to_wait(place, job, saved, watch, awaited);
                if is_stopped {
                    stop_command(&running);
                }
            }
            Err(error) => {
                tracing::warn!(job = job.number, error, "a wait is lost");
                let running = running(place, job);
                thread::spawn({
                    let jobs = Arc::clone(self);
                    move || jobs.finish(&running)
                });
            }
        }
        Ok(())
    }

    fn awaited(&self, place: &Place, job: &Job) -> Awaited {
        let running = lock(&self.running).get(&job.id).cloned();
        Awaited {
            id: job.id,
            folder: place.folder(job.number, job.id),
            ended: running.map(|running| running.ended.clone()),
        }
    }

    fn see_to_wait(
        self: &Arc<Self>,
        place: &Place,
        job: Job,
        saved: Saved,
        watch: Watch,
        awaited: Option<Awaited>,
    ) -> Arc<Running> {
        let running = Arc::new(running(place, job));
        lock(&self.running).insert(running.job.id, Arc::clone(&running));
        let (jobs, seen_to) = (Arc::clone(self), Arc::clone(&running));
        Handle::current().spawn(async move {
            let stopped = running.wait.clone().unwrap_or_default();
            let Saved { wait, until_ms, .. } = saved;
            let outcome = select! {
                biased;
                // The next daemon goes on with it.
                () = jobs.shutdown.cancelled() => return,
                () = stopped.cancelled() => None,
                outcome = outcome(watch, wait.what, awaited, until_ms) => Some(outcome),
            };
            // Like the end of a command: it can take long until it is saved.
            thread::spawn(move || jobs.end_wait(&running, &wait, outcome));
        });
        seen_to
    }

    /// `None` when somebody stopped it.
    fn end_wait(&self, running: &Running, wait: &Wait, outcome: Option<Outcome>) {
        let job = &running.job;
        if let (What::Job, Some(Outcome::JobEnded)) = (wait.what, &outcome) {
            if let Err(error) = lock(&self.store).forget_job(job.id) {
                tracing::warn!(job = job.number, %error, "a wait that is over could not be deleted");
            }
            lock(&self.running).remove(&job.id);
            running.ended.cancel();
            return;
        }
        let state = match outcome {
            Some(_) => JobState::Ended,
            None => JobState::Stopped,
        };
        let (ending, more, message_state, reason) = match outcome {
            Some(outcome) => {
                let (how, more, state, reason) = end(wait, outcome);
                (format!("ended: {how}"), more, state, reason)
            }
            None => (
                "was stopped".into(),
                String::new(),
                SessionMessageState::Cancelled,
                Some(SessionMessage::CANCELLED),
            ),
        };
        let finished_ms = Utc::now().timestamp_millis();
        let took = text::duration(milliseconds(finished_ms - job.started_ms));
        let name = text::name(&job.command);
        // People and the wake see the first line.
        let text = format!(
            "Job {}, {name}, {ending} (after {took}).\n{more}",
            job.number
        );
        let end = JobEnd {
            state,
            exit: None,
            finished_ms,
            message_state,
            reason,
            result: json!({ "text": text.trim_end() }).to_string(),
        };
        self.finish_as(running, &end);
    }
}

fn running(place: &Place, job: Job) -> Running {
    Running {
        folder: place.folder(job.number, job.id),
        ended: CancellationToken::new(),
        state: Whose::Chat.into(),
        wait: Some(CancellationToken::new()),
        job,
    }
}

impl TurnJobs {
    pub(super) async fn wait(
        &self,
        call: &str,
        mut wait: Wait,
        cwd: &Path,
    ) -> Result<AgentToolResult, String> {
        if !self.waits() || wait.limit() > LONGEST {
            return Err("this chat cannot wait for that".into());
        }
        let started_ms = Utc::now().timestamp_millis();
        let mut awaited = None;
        if let Some(number) = wait.job().or_else(|| self.job_of_log(&wait)) {
            let job = match (wait.job(), self.own_job(number).await) {
                (_, Ok(job)) => Some(job),
                (Some(_), Err(error)) => return Err(error),
                // Its path is that of any other file.
                (None, Err(_)) => None,
            };
            if let (Some(job), Some(place)) = (job, &self.jobs.place) {
                wait.target = Some(number.to_string());
                awaited = Some(self.jobs.awaited(place, &job));
            }
        }
        let folder = awaited.as_ref().map(|job| job.folder.clone());
        let is_over = Awaited::is_over(awaited.as_ref());
        // What has happened before the call counts.
        let (watch, seen) = look(Watch::new(wait.clone(), folder, Vec::new())?).await;
        let outcome = match seen? {
            Some(seen) => Some(Outcome::Seen(seen)),
            None => is_over.then_some(Outcome::JobEnded),
        };
        let asked = Asked {
            call,
            wait: &wait,
            started_ms,
            job: awaited.as_ref().map(|job| job.id),
        };
        if let Some(outcome) = outcome {
            return self.said(&asked, outcome).await;
        }
        if !self.is_woken_later().await {
            return self.hold(&asked, watch, awaited).await;
        }

        let until_ms = started_ms + wait.limit().as_millis() as i64;
        let limit = text::duration(wait.limit());
        let job = Job {
            number: 0,
            id: RequestId::new_v4(),
            session: self.session,
            turn: self.turn,
            call: call.into(),
            message: self.message,
            device: self.device.clone(),
            command: text::start(&wait.words(), COMMAND_BYTES).into(),
            folder: cwd.to_string_lossy().into_owned(),
            state: JobState::Running,
            exit: None,
            started_ms,
            finished_ms: None,
            background: false,
            wait: None,
        };
        let saved = Saved {
            wait,
            until_ms,
            searched: watch.searched().to_vec(),
        };
        let jobs = Arc::clone(&self.jobs);
        let begun = spawn_blocking(move || jobs.begin_wait(job, saved, watch, awaited));
        let mut begun = begun.await.map_err(|error| error.to_string())??;
        let running = begun.running.take().ok_or("the wait is over")?;
        let number = running.job.number;
        lock(&self.told).gone_on.push(running);
        let ended = CancellationToken::new();
        ended.cancel();
        Ok(AgentToolResult {
            details: json!({ "job": number }),
            terminate: true,
            // What the model asked for in the same step may need this to have happened.
            goes_on: Some(GoesOn {
                ended,
                cut_off: true,
            }),
            ..AgentToolResult::text(format!(
                "Job {number} waits for this, for at most {limit}. Your turn ends here, and a new \
                 one starts when it is over."
            ))
        })
    }

    /// The number of the job that printed the file of a `wait`.
    fn job_of_log(&self, wait: &Wait) -> Option<i64> {
        let root = &self.jobs.place.as_ref()?.root;
        let path = wait.path().filter(|_| wait.what == What::Line)?;
        let folder = path.strip_prefix(root).ok()?.components().next()?;
        number_of(folder.as_os_str().to_str()?)
    }

    /// Whether a wake follows when the turn ends for a wait.
    async fn is_woken_later(&self) -> bool {
        let (runtime, session) = (Arc::clone(&self.runtime), self.session);
        let wakes = move || runtime.wakes_in_a_row(session);
        self.woken
            && spawn_blocking(wakes).await.is_ok_and(|wakes| {
                let wakes = wakes.map_err(unreadable);
                wakes.is_ok_and(|wakes| wakes < MOST_IN_A_ROW)
            })
    }

    /// Keep the turn until it has happened, but not for ever and not from the person.
    async fn hold(
        &self,
        asked: &Asked<'_>,
        watch: Watch,
        awaited: Option<Awaited>,
    ) -> Result<AgentToolResult, String> {
        let (wait, limit) = (asked.wait, asked.wait.limit().min(HOLDS));
        let until_ms = asked.started_ms + limit.as_millis() as i64;
        let why = select! {
            () = self.inbox.message_arrived() => {
                "the person has sent a message, and it has not happened so far".into()
            }
            outcome = outcome(watch, wait.what, awaited, until_ms) => match outcome {
                Outcome::TimeIsOver if limit < wait.limit() => {
                    format!("it has not happened within {}", text::duration(limit))
                }
                outcome => return self.said(asked, outcome).await,
            },
        };
        let left = wait.limit().saturating_sub(asked.took()).as_secs().max(1);
        let words = text::name(&wait.words());
        Ok(AgentToolResult::text(format!(
            "{words}: {why}. To go on waiting, call `wait_for` again with limit_secs {left}."
        )))
    }

    /// How a wait ended within its call. Of a job, that is its result.
    async fn said(&self, asked: &Asked<'_>, outcome: Outcome) -> Result<AgentToolResult, String> {
        if let (What::Job, Outcome::JobEnded, Some(job)) = (asked.wait.what, &outcome, asked.job) {
            if let Some(result) = self.take_result(asked.call, job).await? {
                return Ok(AgentToolResult::text(result));
            }
        }
        let (words, took) = (
            text::name(&asked.wait.words()),
            text::duration(asked.took()),
        );
        let (how, more, ..) = end(asked.wait, outcome);
        let text = format!("{words}: {how} (after {took}).\n{more}");
        Ok(AgentToolResult::text(text.trim_end()))
    }
}

/// A call that waits.
struct Asked<'a> {
    call: &'a str,
    wait: &'a Wait,
    started_ms: i64,
    job: Option<RequestId>,
}

impl Asked<'_> {
    fn took(&self) -> Duration {
        milliseconds(Utc::now().timestamp_millis() - self.started_ms)
    }
}
