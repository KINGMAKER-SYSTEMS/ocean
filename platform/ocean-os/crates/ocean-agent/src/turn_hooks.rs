//! Tells the `TurnEnd` and `Notification` hooks of `ocean.toml` about a turn.
//! They run beside Ocean: no turn waits for one.

use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        Arc, Mutex, PoisonError,
    },
    time::Duration,
};

use anyhow::Context as _;
use ocean_core::{classify_session, SessionId};
use ocean_hooks::{
    turn::{tell, News, Outcome, TurnPayload, Waiting},
    HookEvent, HooksConfig, PAYLOAD_VERSION,
};
use ocean_runtime::AgentEvent;
use tokio::{runtime::Handle, sync::mpsc::UnboundedReceiver, task::spawn_blocking, time::timeout};
use tokio_util::task::TaskTracker;

use crate::{
    session::{self, Session},
    settings, AgentRuntime, Settings, SettingsProblem,
};

/// How long a turn may give no sign of life before somebody is told.
const SILENCE: Duration = Duration::from_secs(10 * 60);
/// How long the hooks that still run may hold up the end of the daemon.
const LAST_HOOKS: Duration = Duration::from_secs(5);

impl AgentRuntime {
    /// What the `Notification` hooks hear about the next turn of a session.
    pub fn turn_notices(&self, session_id: SessionId) -> TurnNotices {
        self.turn_hooks.notices(session_id, SILENCE)
    }

    /// Let the hooks of the last turns finish before the daemon exits, which
    /// kills them.
    pub async fn finish_turn_hooks(&self) {
        let running = &self.turn_hooks.running;
        running.close();
        if timeout(LAST_HOOKS, running.wait()).await.is_err() {
            tracing::warn!(count = running.len(), "hooks still run; stopping them");
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct TurnHooks {
    config_dir: PathBuf,
    in_effect: Arc<Mutex<InEffect>>,
    running: TaskTracker,
}

/// The hooks of the last file that could be read, and what is wrong with them
/// in the file as it was last seen.
#[derive(Debug)]
struct InEffect {
    hooks: HooksConfig,
    problems: Vec<SettingsProblem>,
}

impl TurnHooks {
    pub(crate) fn new(config_dir: PathBuf, settings: &Settings) -> Self {
        Self {
            config_dir,
            in_effect: Arc::new(Mutex::new(InEffect {
                hooks: settings.config.hooks.clone(),
                problems: settings.hook_problems(),
            })),
            running: TaskTracker::new(),
        }
    }

    /// The hooks of the file as it is now, so `ocean hooks add` counts at once.
    /// While it is not TOML, the last ones stay in effect. A new mistake is
    /// logged, because `/health` shows only those of the start.
    pub(crate) fn config(&self) -> HooksConfig {
        let mut in_effect = self
            .in_effect
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let now = Settings::load(&self.config_dir);
        let problems = now.hook_problems();
        let broken = problems
            .iter()
            .find(|problem| problem.section == settings::FILE);
        if problems != in_effect.problems {
            if let Some(SettingsProblem { line, .. }) = broken {
                tracing::warn!(
                    line,
                    "ocean.toml cannot be read; the last hooks stay in effect"
                );
            } else {
                for problem in &problems {
                    tracing::warn!(%problem, "a hook setting in ocean.toml is not in effect");
                }
            }
        }
        if broken.is_none() {
            in_effect.hooks = now.config.hooks;
        }
        in_effect.problems = problems;
        in_effect.hooks.clone()
    }

    fn tell(
        &self,
        event: HookEvent,
        payload: impl FnOnce(&Path) -> anyhow::Result<TurnPayload> + Send + 'static,
    ) {
        // Without a runtime the daemon is on its way out.
        let Ok(runtime) = Handle::try_current() else {
            return;
        };
        let hooks = self.clone();
        let read = move || -> anyhow::Result<_> {
            let config = hooks.config();
            if config.count_for(event) == 0 {
                return Ok(None);
            }
            Ok(Some((payload(&hooks.config_dir)?, config)))
        };
        let run = async move {
            let warnings = match spawn_blocking(read).await {
                Ok(Ok(Some((payload, config)))) => tell(&config, &payload).await,
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(error)) => vec![format!("{error:#}")],
            };
            for warning in warnings {
                tracing::warn!(event = event.as_str(), %warning, "hook failed");
            }
        };
        self.running.spawn_on(run, &runtime);
    }

    /// Note how the latest turn of a saved session ended, and that it ran until
    /// `until_ms`. Its hooks run when the note is dropped.
    pub(crate) fn ended(&self, session: &Session, until_ms: i64) -> Option<Ended> {
        let outcome = outcome(session)?;
        Some(Ended {
            hooks: self.clone(),
            payload: Some(payload(session, News::TurnEnd { outcome }, until_ms)?),
        })
    }

    pub(crate) fn notices(&self, session_id: SessionId, silence: Duration) -> TurnNotices {
        TurnNotices(Arc::new(NoticedTurn {
            hooks: self.clone(),
            session_id,
            silence,
            asking: AtomicUsize::new(0),
            silence_told: AtomicBool::new(false),
        }))
    }
}

pub(crate) struct Ended {
    hooks: TurnHooks,
    payload: Option<TurnPayload>,
}

impl Drop for Ended {
    fn drop(&mut self) {
        if let Some(payload) = self.payload.take() {
            self.hooks.tell(HookEvent::TurnEnd, |_| Ok(payload));
        }
    }
}

fn outcome(session: &Session) -> Option<Outcome> {
    let status = session.last_turn_status.as_deref()?;
    // A stopped turn is saved as a failed one.
    if status == "failed" && session.last_turn_error.as_deref() == Some("cancelled") {
        return Some(Outcome::Cancelled);
    }
    Outcome::ALL
        .into_iter()
        .find(|outcome| outcome.as_str() == status)
}

fn payload(session: &Session, news: News, until_ms: i64) -> Option<TurnPayload> {
    let turn = session.durable_turn.as_ref()?;
    let folder = [&turn.cwd, &session.cwd, &session.workspace_root];
    let cwd = folder.into_iter().flatten().next().cloned();
    let cwd = cwd.unwrap_or_default();
    let messages = session::count_real_user_messages(&session.messages);
    let kind = classify_session(session.client_type.as_deref(), messages, &cwd).kind;
    Some(TurnPayload {
        version: PAYLOAD_VERSION,
        news,
        cwd,
        session_id: session.id.to_string(),
        session_title: session::session_display_title(session),
        turn_id: turn.request_id.to_string(),
        client_type: session.client_type.clone(),
        kind,
        agent: turn.agent.clone(),
        model: session
            .effective_model
            .as_ref()
            .unwrap_or(&session.model)
            .clone(),
        duration_ms: u64::try_from(until_ms - turn.started_ms).unwrap_or_default(),
    })
}

/// Tells the `Notification` hooks when one turn needs a person. Clones are about
/// the same turn.
#[derive(Debug, Clone)]
pub struct TurnNotices(Arc<NoticedTurn>);

#[derive(Debug)]
struct NoticedTurn {
    hooks: TurnHooks,
    session_id: SessionId,
    silence: Duration,
    /// How many tools wait for a person now.
    asking: AtomicUsize,
    silence_told: AtomicBool,
}

/// A question that is open until this is dropped.
#[derive(Debug)]
pub struct Asking(TurnNotices);

impl Drop for Asking {
    fn drop(&mut self) {
        self.0 .0.asking.fetch_sub(1, SeqCst);
    }
}

impl TurnNotices {
    /// A tool waits until somebody allows it. While it does, the turn's silence
    /// is no news.
    pub fn ask_permission(&self) -> Asking {
        self.0.asking.fetch_add(1, SeqCst);
        self.tell(Waiting::PermissionPrompt);
        Asking(self.clone())
    }

    fn tell(&self, notification_type: Waiting) {
        let id = self.0.session_id;
        let news = News::Notification { notification_type };
        let now = ocean_protocol::now_ms();
        self.0.hooks.tell(HookEvent::Notification, move |dir| {
            session::load_resumable(dir, id)?
                .and_then(|session| payload(&session, news, now))
                .with_context(|| format!("session {id} has no turn"))
        });
    }

    fn heard(&self, event: &AgentEvent) {
        if let AgentEvent::ToolExecutionStart { tool_name, .. } = event {
            if tool_name == "component_wait" {
                self.tell(Waiting::Question);
            }
        }
    }

    fn silent(&self) {
        let turn = &self.0;
        if turn.asking.load(SeqCst) == 0 && !turn.silence_told.swap(true, SeqCst) {
            self.tell(Waiting::Silent);
        }
    }
}

/// The next event of a running turn.
pub(crate) async fn next_event(
    notices: Option<&TurnNotices>,
    events: &mut UnboundedReceiver<AgentEvent>,
) -> Option<AgentEvent> {
    let Some(notices) = notices else {
        return events.recv().await;
    };
    loop {
        match timeout(notices.0.silence, events.recv()).await {
            Ok(event) => {
                event.iter().for_each(|event| notices.heard(event));
                return event;
            }
            Err(_) => notices.silent(),
        }
    }
}
