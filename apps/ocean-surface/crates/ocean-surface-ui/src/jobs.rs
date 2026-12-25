//! The commands that go on in the background: those of the open chat in one line each
//! below it, and those of all chats among the running work of the Island.
//! `Daemon::fetch_attention` keeps the list. The door for connected devices lets none of
//! this through, so there the list stays empty.

use chrono::DateTime;
use gloo_net::http::Request;
use leptos::prelude::*;
use serde::Deserialize;
use serde_json::Value;
use wasm_bindgen_futures::spawn_local;

use crate::daemon::{concise_error, Daemon};
use crate::device::in_time;
use crate::room_messages::viewer_time;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Job {
    /// Its number, which people use.
    pub job: i64,
    pub session_id: Option<String>,
    pub command: String,
    state: String,
    /// Otherwise a turn still waits for it and shows it.
    background: bool,
    started_ms: i64,
}

impl Job {
    /// When it began, as the times of requests are written.
    pub(crate) fn since(&self) -> String {
        DateTime::from_timestamp_millis(self.started_ms)
            .unwrap_or_default()
            .to_rfc3339()
    }

    /// The time of day when it began. Ocean ends a command after some hours.
    fn time(&self) -> String {
        let at = viewer_time(&self.since());
        at.map_or_else(String::new, |at| at.format("%H:%M").to_string())
    }
}

#[derive(Clone, Copy)]
pub struct Jobs {
    pub(crate) running: RwSignal<Vec<Job>>,
    /// The numbers of those that were told to stop.
    pub(crate) stopping: RwSignal<Vec<i64>>,
}

impl Jobs {
    pub(crate) fn new() -> Self {
        Self {
            running: RwSignal::new(Vec::new()),
            stopping: RwSignal::new(Vec::new()),
        }
    }
}

/// None if Ocean did not say.
pub(crate) async fn running_jobs(base: &str) -> Option<Vec<Job>> {
    let request = Request::get(&format!("{base}/v1/jobs")).query([("running", "true")]);
    let answer = in_time(request).await?;
    listed(&answer.text().await.ok()?)
}

fn listed(answer: &str) -> Option<Vec<Job>> {
    #[derive(Deserialize)]
    struct Listed {
        jobs: Vec<Job>,
    }
    let mut jobs = serde_json::from_str::<Listed>(answer).ok()?.jobs;
    // An older Ocean lists the ended ones too.
    jobs.retain(|job| job.background && job.state == "running");
    Some(jobs)
}

/// Why a job was not stopped, or nothing.
fn refusal(ok: bool, answer: &str) -> Option<String> {
    let answer: Value = serde_json::from_str(answer).unwrap_or_default();
    if ok && answer["ok"] == true {
        return None;
    }
    let why = answer["error"].as_str().unwrap_or("Ocean did not answer");
    Some(why.replace('_', " "))
}

impl Daemon {
    pub fn stop_job(&self, number: i64) {
        let stopping = self.jobs.stopping;
        if stopping.with_untracked(|numbers| numbers.contains(&number)) {
            return;
        }
        stopping.update(|numbers| numbers.push(number));
        let daemon = self.clone();
        let base = self.url.get_untracked().trim_end_matches('/').to_string();
        spawn_local(async move {
            let sent = Request::post(&format!("{base}/v1/jobs/{number}/stop")).send();
            let why = match sent.await {
                Ok(answer) => {
                    let ok = answer.ok();
                    refusal(ok, &answer.text().await.unwrap_or_default())
                }
                Err(error) => Some(error.to_string()),
            };
            if let Some(why) = why {
                let concise = format!("stop failed: {}", concise_error(&why));
                daemon.status.set(concise.clone());
                daemon.status_detail.set(Some((concise, why)));
            }
            // It may be gone, whatever the answer was.
            if let Some(running) = running_jobs(&base).await {
                daemon.jobs.running.set(running);
            }
            stopping.update(|numbers| numbers.retain(|other| *other != number));
        });
    }
}

fn of_chat(jobs: &[Job], chat: Option<&str>) -> Vec<Job> {
    let its = |job: &&Job| chat.is_some() && job.session_id.as_deref() == chat;
    jobs.iter().filter(its).cloned().collect()
}

/// They look like the helpers of the chat, which stand above them.
#[component]
pub fn BackgroundCommands(daemon: Daemon) -> impl IntoView {
    let (chat, Jobs { running, stopping }) = (daemon.session_id, daemon.jobs);
    let its =
        Memo::new(move |_| chat.with(|chat| running.with(|jobs| of_chat(jobs, chat.as_deref()))));
    let daemon = StoredValue::new(daemon);
    view! {
        <Show when=move || !its.with(Vec::is_empty)>
            <ul class="helpers" aria-label="Commands in the background">
                <For each=move || its.get() key=|job| job.job let:job>
                    <li class="helpers__one">
                        <span class="helpers__title" title=job.command.clone()>
                            {job.command.clone()}
                        </span>
                        <span class="helpers__doing">"· since " {job.time()}</span>
                        <button
                            type="button"
                            aria-label="Stop this command"
                            disabled=move || stopping.with(|numbers| numbers.contains(&job.job))
                            on:click=move |_| daemon.with_value(|daemon| daemon.stop_job(job.job))
                        >
                            "Stop"
                        </button>
                    </li>
                </For>
            </ul>
        </Show>
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn job(number: i64, chat: &str, state: &str, background: bool) -> Value {
        json!({
            "job": number, "id": "7c1d2f9e-1111-4222-8333-944445555666", "session_id": chat,
            "turn_id": null, "command": format!("make {number}"), "folder": "/w",
            "state": state, "exit": null, "background": background,
            "started_ms": 1_798_106_520_000_i64, "finished_ms": null,
        })
    }

    #[test]
    fn a_chat_shows_its_own_commands_that_still_run_in_the_background() {
        let answer = json!({ "ok": true, "jobs": [
            job(4, "c1", "running", true),
            job(3, "c1", "running", false),
            job(2, "c2", "running", true),
            job(1, "c1", "ended", true),
        ] });
        let jobs = listed(&answer.to_string()).unwrap();
        let numbers = |jobs: &[Job]| jobs.iter().map(|job| job.job).collect::<Vec<_>>();
        assert_eq!(numbers(&jobs), [4, 2]);
        assert_eq!(numbers(&of_chat(&jobs, Some("c1"))), [4]);
        assert!(of_chat(&jobs, None).is_empty());
        assert!(jobs[0].since().starts_with("2026-12-24T"));
        assert_eq!(jobs[0].time(), "10:02");
        assert!(listed(r#"{"error":"not_for_devices"}"#).is_none());
    }

    #[test]
    fn a_command_that_did_not_stop_says_why() {
        assert_eq!(
            refusal(true, r#"{"ok":true,"job":{"state":"stopped"}}"#),
            None
        );
        let gone = refusal(false, r#"{"ok":false,"error":"job_not_found"}"#);
        assert_eq!(gone.as_deref(), Some("job not found"));
        assert_eq!(
            refusal(false, "<html>").as_deref(),
            Some("Ocean did not answer")
        );
    }
}
