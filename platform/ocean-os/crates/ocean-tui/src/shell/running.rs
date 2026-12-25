//! What the FLOW rail shows, asked of the daemon: `GET /v1/running` (what runs
//! and what needs a person), `GET /v1/host-sessions` (the sessions of other
//! programs) and the two cards below them.
//!
//! The first one is asked all the time, because something new opens a hidden
//! rail. The others are asked only while somebody looks at the rail.

use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use ocean_agent_sdk::AgentSessionId;
use ocean_core::{RequestId, SessionKind};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use tokio::{
    sync::{mpsc, Notify},
    time::Instant,
};

use super::{action::Action, client::DaemonClient, flow_panel::FactoryCounts, helpers::Helper};

const POLL_EVERY: Duration = Duration::from_secs(5);
/// Other programs' sessions are read from their files, and the factory has a
/// server of its own, so both are asked less often.
const SLOW_POLL_EVERY: Duration = Duration::from_secs(30);
/// Where the `aw` console reaches AgentsWorld's control API by default.
const FACTORY_DEFAULT_URL: &str = "http://127.0.0.1:4795";

/// The answer of `GET /v1/running`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct RunningList {
    pub running: Vec<RunningTurn>,
    pub needs_you: Vec<NeedsYou>,
    /// What chats have given to helpers. An older daemon does not tell.
    #[serde(default)]
    pub helpers: Vec<Helper>,
}

/// A turn that runs now.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RunningTurn {
    pub turn: String,
    pub chat: Option<AgentSessionId>,
    pub title: String,
    #[serde(default)]
    pub kind: Option<SessionKind>,
    pub model: Option<String>,
    pub folder: Option<PathBuf>,
    pub state: String,
    pub started_ms: Option<i64>,
    /// The tool at work.
    pub tool: Option<String>,
    /// Ocean started it by itself. An older daemon never does.
    #[serde(default)]
    pub wake: bool,
    /// Set while no provider can serve it. Then it does not run.
    pub waiting: Option<ProviderWait>,
}

/// A turn that goes on by itself.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ProviderWait {
    /// Cancels it, or starts it now.
    pub message: RequestId,
    /// The turn that stopped.
    pub turn: RequestId,
    pub provider: String,
    pub until_ms: i64,
}

/// Something that waits for a person.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct NeedsYou {
    pub id: String,
    pub kind: Need,
    pub chat: Option<AgentSessionId>,
    pub title: String,
    pub folder: Option<PathBuf>,
    pub since_ms: i64,
    pub text: String,
    pub until_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Need {
    Question,
    Failed,
    Stuck,
    PlanEmpty,
    /// A kind that a newer daemon added.
    #[serde(other)]
    Other,
}

impl NeedsYou {
    /// Whether nothing is left to do once a person has looked at `chat`. A
    /// question stays until it is answered, or no other screen would show it.
    pub fn is_over_when_seen_in(&self, chat: AgentSessionId) -> bool {
        self.chat == Some(chat) && matches!(self.kind, Need::Failed | Need::Stuck)
    }
}

/// Why there is no list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoList {
    /// The daemon is older than the route.
    Older,
    Unreachable,
}

/// A session of Claude Code, Codex or Pi on this computer.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ProgramSession {
    pub program: String,
    pub id: String,
    pub title: Option<String>,
    pub folder: PathBuf,
    pub updated_ms: u64,
    pub active: bool,
    /// Opens the session again when run in `folder`.
    pub resume: String,
}

/// How the app steers the task that asks.
#[derive(Default)]
pub struct FlowPoll {
    looked_at: AtomicBool,
    wake: Notify,
}

impl FlowPoll {
    /// Somebody looks at the rail, or no longer. Its first look is not stale.
    pub fn set_looked_at(&self, looked_at: bool) {
        if !self.looked_at.swap(looked_at, Ordering::Relaxed) && looked_at {
            self.ask_now();
        }
    }

    pub fn ask_now(&self) {
        self.wake.notify_one();
    }
}

/// Ask until nobody takes the answers any more.
pub fn spawn_poll(
    client: DaemonClient,
    poll: Arc<FlowPoll>,
    actions: mpsc::UnboundedSender<Action>,
) {
    let factory = std::env::var("AGENTSWORLD_URL").unwrap_or_default();
    let factory = match factory.trim().trim_end_matches('/') {
        "" => FACTORY_DEFAULT_URL,
        url => url,
    };
    let factory = format!("{factory}/api/v1/live");
    tokio::spawn(async move {
        let mut slow_due = Instant::now();
        while !actions.is_closed() {
            let looked_at = poll.looked_at.load(Ordering::Relaxed);
            let slow = looked_at && Instant::now() >= slow_due;
            if slow {
                slow_due = Instant::now() + SLOW_POLL_EVERY;
            }
            let send = |action| {
                let _ = actions.send(action);
            };
            tokio::join!(
                async { send(Action::FlowRunning(client.running().await)) },
                async {
                    if looked_at {
                        let host = json(client.request(Method::GET, "/v1/host")).await;
                        send(Action::FlowHost(host.map(Box::new)));
                    }
                },
                async {
                    if slow {
                        if let Some(sessions) = client.program_sessions().await {
                            send(Action::FlowPrograms(sessions));
                        }
                    }
                },
                async {
                    if slow {
                        let live = json(client.request_elsewhere(&factory)).await;
                        let counts = live.and_then(|live| FactoryCounts::from_live(&live));
                        send(Action::FlowFactory(counts));
                    }
                },
            );
            let _ = tokio::time::timeout(POLL_EVERY, poll.wake.notified()).await;
        }
    });
}

/// The answer to `request`, or nothing when there is no good one.
async fn json<T: serde::de::DeserializeOwned>(request: reqwest::RequestBuilder) -> Option<T> {
    let answer = request.send().await.ok()?.error_for_status().ok()?;
    answer.json().await.ok()
}

impl DaemonClient {
    pub async fn running(&self) -> Result<RunningList, NoList> {
        let answer = self.request(Method::GET, "/v1/running").send().await;
        let answer = answer.map_err(|_| NoList::Unreachable)?;
        if answer.status() == StatusCode::NOT_FOUND {
            return Err(NoList::Older);
        }
        let answer = answer.error_for_status();
        let list = answer.map_err(|_| NoList::Unreachable)?.json().await;
        list.map_err(|_| NoList::Unreachable)
    }

    /// The sessions of other programs. Their resume commands are for this
    /// computer, so no other daemon is asked for them.
    async fn program_sessions(&self) -> Option<Vec<ProgramSession>> {
        #[derive(Deserialize)]
        struct Answer {
            sessions: Vec<ProgramSession>,
        }
        if !self.is_on_this_computer() {
            return None;
        }
        let answer = json::<Answer>(self.request(Method::GET, "/v1/host-sessions")).await?;
        Some(answer.sessions)
    }

    /// Take one entry off the list of what needs a person.
    pub async fn see(&self, id: &str, poll: &FlowPoll) -> Result<(), String> {
        let request = self.request(Method::POST, "/v1/running/seen");
        let answer = request.json(&serde_json::json!({ "id": id })).send().await;
        let answer = answer.and_then(|answer| answer.error_for_status());
        poll.ask_now();
        answer.map(drop).map_err(|error| error.to_string())
    }

    /// A person looked at this chat, so what it had to report is seen.
    pub async fn see_chat(&self, chat: AgentSessionId, poll: &FlowPoll) {
        let Ok(list) = self.running().await else {
            return;
        };
        for entry in list.needs_you {
            if entry.is_over_when_seen_in(chat) {
                if let Err(error) = self.see(&entry.id, poll).await {
                    tracing::warn!(%error, "the daemon did not hear that a chat was seen");
                }
            }
        }
    }
}
