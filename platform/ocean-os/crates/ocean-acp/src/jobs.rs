//! `/jobs` in the editor: the commands of the chat that go on in the background and what it
//! waits for, and `/jobs stop <number>`. The daemon answers it, and no turn runs for it.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_client_protocol::schema::{
    AvailableCommand, AvailableCommandInput, AvailableCommandsUpdate, SessionUpdate,
    UnstructuredCommandInput,
};
use anyhow::{Context as _, Result};
use serde::Deserialize;
use serde_json::Value;

use crate::daemon::DaemonClient;

const NONE: &str = "No command of this chat runs in the background, and it waits for nothing.";
const USAGE: &str = "Write `/jobs`, or `/jobs stop <number>`.";
/// The daemon waits for the end of what it stops.
const LIMIT: Duration = Duration::from_secs(20);

/// Tells the editor to offer the command.
pub fn offered() -> SessionUpdate {
    let input = UnstructuredCommandInput::new("stop <number>");
    let command = AvailableCommand::new("jobs", "commands and waits in the background")
        .input(AvailableCommandInput::Unstructured(input));
    SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(vec![command]))
}

#[derive(Debug, PartialEq, Eq)]
pub enum Asked {
    List,
    Stop(i64),
    Unclear,
}

/// What `prompt` asks for, or `None` if it is a message for the agent.
pub fn asked(prompt: &str) -> Option<Asked> {
    let words: Vec<_> = prompt.split_whitespace().collect();
    let ["/jobs", rest @ ..] = &words[..] else {
        return None;
    };
    Some(match rest {
        [] => Asked::List,
        ["stop", number] => number.parse().map_or(Asked::Unclear, Asked::Stop),
        _ => Asked::Unclear,
    })
}

#[derive(Deserialize)]
struct Job {
    job: i64,
    command: String,
    state: String,
    background: bool,
    started_ms: u64,
    /// Set when it is no command: the chat waits for something.
    wait: Option<Wait>,
}

#[derive(Deserialize)]
struct Wait {
    until_ms: u64,
}

/// What the chat shows. A chat without a `session` has not had a turn yet.
pub async fn answer(client: &DaemonClient, session: Option<&str>, asked: Asked) -> Result<String> {
    match (asked, session) {
        (Asked::Unclear, _) => Ok(USAGE.into()),
        (Asked::Stop(number), _) => {
            let request = client.post(&format!("/v1/jobs/{number}/stop"));
            let answer = ask(request).await?;
            let state = answer["job"]["state"].as_str();
            Ok(
                match state.context("the daemon did not say what became of it")? {
                    "running" => format!("Job {number} has been told to stop."),
                    state => format!("Job {number}: {state}."),
                },
            )
        }
        (Asked::List, None) => Ok(NONE.into()),
        (Asked::List, Some(session)) => {
            let request = client.get("/v1/jobs");
            let request = request.query(&[("session_id", session), ("running", "true")]);
            let mut answer = ask(request).await?;
            let jobs: Option<Vec<Job>> = serde_json::from_value(answer["jobs"].take()).ok();
            let jobs = jobs.context("the daemon sent no list of jobs")?;
            Ok(list(&jobs, now_ms()))
        }
    }
}

async fn ask(request: reqwest::RequestBuilder) -> Result<Value> {
    let answer = request.timeout(LIMIT).send().await?;
    let status = answer.status();
    let body: Value = answer.json().await.unwrap_or_default();
    if status.is_success() {
        return Ok(body);
    }
    Err(match body["error"].as_str() {
        Some("job_not_found") => anyhow::anyhow!("there is no job with this number"),
        Some(why) => anyhow::anyhow!("{}", why.replace('_', " ")),
        None => anyhow::anyhow!("the daemon answered {status}"),
    })
}

fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_millis() as u64)
}

fn list(jobs: &[Job], now_ms: u64) -> String {
    // An older daemon lists the ended ones too, and a turn shows its own.
    let running = |job: &&Job| job.background && job.state == "running";
    let lines: Vec<_> = jobs
        .iter()
        .filter(running)
        .map(|job| {
            let minutes = now_ms.saturating_sub(job.started_ms) / 60_000;
            let left = job.wait.as_ref().map_or(String::new(), |wait| {
                let left = wait.until_ms.saturating_sub(now_ms).div_ceil(60_000);
                format!(", for another {left} min at most")
            });
            // Backticks would end the code, and a line break the list.
            let command = job.command.replace('`', "'").replace('\n', " ");
            format!("- job {}, {minutes} min{left}: `{command}`", job.job)
        })
        .collect();
    if lines.is_empty() {
        return NONE.into();
    }
    format!(
        "{}\n\nStop one with `/jobs stop <number>`.",
        lines.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_command_itself_is_not_for_the_agent() {
        assert_eq!(asked(" /jobs\n"), Some(Asked::List));
        assert_eq!(asked("/jobs stop 12"), Some(Asked::Stop(12)));
        for unclear in ["/jobs stop", "/jobs stop it", "/jobs 12"] {
            assert_eq!(asked(unclear), Some(Asked::Unclear), "{unclear}");
        }
        for message in ["", "/jobsite", "what does /jobs do", "jobs"] {
            assert_eq!(asked(message), None, "{message}");
        }
    }

    #[test]
    fn the_list_has_what_still_runs_in_the_background() {
        let job = |number: i64, state: &str, background: bool| {
            json!({
                "job": number, "command": "make `all`\nmake b", "state": state,
                "background": background, "started_ms": 60_000,
            })
        };
        let jobs = json!([
            job(4, "running", true),
            job(3, "running", false),
            job(2, "ended", true)
        ]);
        let jobs: Vec<Job> = serde_json::from_value(jobs).unwrap();
        assert_eq!(
            list(&jobs, 360_000),
            "- job 4, 5 min: `make 'all' make b`\n\nStop one with `/jobs stop <number>`."
        );
        assert_eq!(list(&jobs[1..], 0), NONE);
        let mut wait = job(5, "running", true);
        wait["command"] = "wait_for /work/done".into();
        wait["wait"] = json!({ "what": "file", "until_ms": 3_660_000 });
        let wait: Job = serde_json::from_value(wait).unwrap();
        assert!(list(&[wait], 360_000)
            .starts_with("- job 5, 5 min, for another 55 min at most: `wait_for /work/done`\n"));
    }
}
