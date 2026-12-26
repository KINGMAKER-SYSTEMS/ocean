//! A bash call whose command is a job, so that it can go on after the call.

use serde_json::json;
use tokio::time::{interval, sleep, Duration, MissedTickBehavior};

use super::{BashTool, Capture, BACKGROUND, DEFAULT_TIMEOUT_MS, MAX_CAPTURE_BYTES};
use crate::artifacts::MAX_DURABLE_ENTRY_BYTES;
use crate::jobs::{folder::ShellExit, text, Folder, How, Job, JobHost, Stream, What};
use crate::progress::ToolProgress;
use crate::types::{AgentToolResult, GoesOn};

/// How long a call without a time limit of its own holds the turn.
const PATIENCE: Duration = Duration::from_millis(DEFAULT_TIMEOUT_MS);

/// How long a command may still take when a person's message waits. Most are done
/// by then, and end their call as if nothing had come.
const GRACE: Duration = Duration::from_millis(500);

/// How often the call looks at what the command has printed.
const LOOK_EVERY: Duration = Duration::from_millis(100);
const LOOK_BYTES: usize = 256 * 1024;

/// How a call runs its command.
pub(super) struct Terms {
    /// The time limit that the model chose, if any.
    pub(super) limit: Option<Duration>,
    /// The same as the model wrote it.
    pub(super) reported_limit_ms: u64,
    /// Whether the model asked for a job right away.
    pub(super) background: bool,
    /// Whether it begins with a sleep that is too long for the call.
    pub(super) sleeps: bool,
}

/// Why a call returns before its command is over.
enum Why {
    Asked,
    Sleeps,
    Patience,
    Message,
    /// Only something that the shell started still runs.
    ShellEnded(ShellExit),
}

/// Shows the output of a job while the call waits.
struct Live<'a> {
    folder: &'a Folder,
    streams: [(Stream, u64, ToolProgress); 2],
}

impl Live<'_> {
    fn look(&mut self) {
        for (stream, seen, progress) in &mut self.streams {
            let new = self.folder.read(*stream, *seen, LOOK_BYTES);
            if !new.bytes.is_empty() {
                progress.output(&new.bytes);
                *seen = new.from + new.bytes.len() as u64;
            }
        }
    }
}

impl BashTool {
    /// Wait for a job that has started, until it ends or goes on without its call.
    pub(super) async fn run_job(
        &self,
        host: &dyn JobHost,
        job: Box<dyn Job>,
        terms: Terms,
        progress: ToolProgress,
    ) -> Result<AgentToolResult, String> {
        if terms.background {
            return go_on(host, job, Why::Asked).await;
        }
        if terms.sleeps {
            return go_on(host, job, Why::Sleeps).await;
        }
        let ended = job.ended();
        let why = {
            let folder = job.folder();
            let mut live = Live {
                folder,
                streams: [
                    (Stream::Out, 0, progress.clone()),
                    (Stream::Err, 0, progress),
                ],
            };
            let mut look = interval(LOOK_EVERY);
            look.set_missed_tick_behavior(MissedTickBehavior::Delay);
            let message = async {
                host.message_arrived().await;
                sleep(GRACE).await;
            };
            tokio::pin!(message);
            let patience = sleep(PATIENCE);
            tokio::pin!(patience);
            loop {
                tokio::select! {
                    biased;
                    () = ended.cancelled() => break None,
                    _ = look.tick() => {
                        live.look();
                        if let Some(exit) = folder.shell() {
                            break Some(Why::ShellEnded(exit));
                        }
                    }
                    () = &mut message => break Some(Why::Message),
                    () = &mut patience, if terms.limit.is_none() => break Some(Why::Patience),
                }
            }
        };
        match why {
            Some(why) => go_on(host, job, why).await,
            None => self.over(job, terms.reported_limit_ms),
        }
    }

    /// The result of a command that is over, as without a job.
    fn over(&self, job: Box<dyn Job>, limit_ms: u64) -> Result<AgentToolResult, String> {
        let folder = job.folder();
        let [stdout, stderr] = Stream::ALL.map(|stream| self.capture(folder, stream));
        let end = folder.exit();
        let how = end.as_ref().map(|end| &end.how);
        let shell = end.as_ref().and_then(|end| end.shell.clone());
        let result = match (how, shell) {
            (Some(How::Ended), Some(ShellExit { code, note })) => {
                Ok(self.render(stdout, stderr, Some(code), &note))
            }
            (Some(How::TimedOut), _) => Err(self.timed_out(stdout, stderr, limit_ms)),
            (Some(How::NotStarted(error)), _) => Err(format!("spawn: {error}")),
            _ => {
                let ending = text::ending(end.as_ref());
                let printed = text::printed(folder);
                Err(format!("the command {ending}\n{printed}"))
            }
        };
        job.returned();
        result
    }

    fn capture(&self, folder: &Folder, stream: Stream) -> Capture {
        let cap = match self.artifacts {
            Some(_) => MAX_DURABLE_ENTRY_BYTES,
            None => MAX_CAPTURE_BYTES,
        };
        let part = folder.read(stream, 0, cap);
        Capture {
            // A stream without its beginning is not complete.
            bytes: if part.from == 0 {
                part.bytes
            } else {
                Vec::new()
            },
            total: usize::try_from(folder.printed(stream)).unwrap_or(usize::MAX),
            failed: false,
        }
    }
}

/// Return from the call and let the command go on.
async fn go_on(host: &dyn JobHost, job: Box<dyn Job>, why: Why) -> Result<AgentToolResult, String> {
    let (number, ended) = (job.number(), job.ended());
    let printed = text::printed(job.folder());
    let log = text::log(job.folder());
    let cut_off = matches!(why, Why::Sleeps | Why::Patience | Why::Message);
    let (exit, note) = match why {
        Why::Asked => (None, format!("job {number} runs in the background")),
        Why::Sleeps => {
            let note = format!(
                "it begins with a long sleep, so it runs in the background as job {number}"
            );
            (None, note)
        }
        Why::Patience => {
            let minutes = PATIENCE.as_secs() / 60;
            let note = format!(
                "still running after {minutes} minutes; it goes on in the background as job {number}"
            );
            (None, note)
        }
        Why::Message => {
            let note = format!(
                "the person sent a message; the command goes on in the background as job {number}"
            );
            (None, note)
        }
        Why::ShellEnded(ShellExit { code, note }) => {
            let note = format!("exit {code}{note}{BACKGROUND} is still running as job {number}");
            (Some(code), note)
        }
    };
    job.goes_on().await?;
    let gap = match printed.as_str() {
        "" => "",
        printed if printed.ends_with('\n') => "\n",
        _ => "\n\n",
    };
    let hears = match host.waits().contains(&What::Job) && !host.goes_on_by_itself() {
        true => format!(
            "you get its result when it ends, between two steps or with the next message of this \
             chat. No turn starts here by itself, so if you need it now, call `wait_for` with job \
             {number}; `jobs` shows and stops it"
        ),
        false => "you get its result when it ends: between two steps, in a turn that starts by \
             itself, or with the next message of this chat. So do not wait with sleep: when \
             nothing else is left to do, end your turn; `jobs` shows and stops it"
            .into(),
    };
    let mut result = AgentToolResult::text(format!("{printed}{gap}[{note}; {log}; {hears}]"));
    result.details = json!({ "job": number, "exit_code": exit });
    result.goes_on = Some(GoesOn { ended, cut_off });
    Ok(result.bounded())
}
