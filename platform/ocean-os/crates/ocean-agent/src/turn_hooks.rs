//! Listens to running turns, and tells the `TurnEnd`, `Notification` and `SessionEnd`
//! hooks of `ocean.toml` about them. These hooks run beside Ocean: no turn waits for
//! one. It also reads the hooks for a turn, see `step_hooks`.

use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    future::pending,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc, Mutex, MutexGuard, PoisonError, Weak,
    },
    time::Duration,
};

use anyhow::Context as _;
use ocean_core::{classify_session, RequestId, SessionId};
use ocean_hooks::{
    payload::{About, EndReason, News, Outcome, Payload, Waiting},
    HookEvent, HooksConfig,
};
use ocean_runtime::AgentEvent;
use tokio::{
    runtime::Handle,
    sync::{mpsc::UnboundedReceiver, watch},
    task::spawn_blocking,
    time::{sleep, timeout, Instant},
};
use tokio_util::task::TaskTracker;

use crate::{
    hook_log::{warn, HookLog},
    session::{self, Session},
    AgentRuntime, Settings, SettingsProblem,
};

/// What silent means, for the `Notification` hooks and for `GET /v1/running`: a
/// turn gave no sign of life for this long, and it does not wait for a person.
/// `OCEAN_STUCK_SECONDS` sets another time.
const SILENCE: Duration = Duration::from_secs(10 * 60);
/// While a tool is at work, silence takes this many times longer. A long build
/// often prints nothing.
const TOOL_PATIENCE: u32 = 3;
/// The tool that waits until somebody answers a form or a choice.
const QUESTION_TOOL: &str = "component_wait";
/// A chat that nobody has used for this long has ended, as far as the hooks know. It
/// goes on with the next message.
const CHAT_IDLE: Duration = Duration::from_secs(30 * 60);
/// How often the clock is looked at while a chat is idle. A computer that slept has
/// missed the time, and Tokio would only then start to wait.
const LOOK: Duration = Duration::from_secs(60);
/// How long the hooks that still run may hold up the end of the daemon.
const LAST_HOOKS: Duration = Duration::from_secs(5);

impl AgentRuntime {
    /// Listens to a turn, for the `Notification` hooks and [`Self::turn_signs`].
    pub fn turn_notices(&self, turn: RequestId, session_id: SessionId) -> TurnNotices {
        self.turn_hooks
            .notices(turn, session_id, self.turn_hooks.silence)
    }

    /// Changes whenever a `Notification` hook is told: a turn needs a person now.
    pub fn somebody_needed(&self) -> watch::Receiver<()> {
        self.turn_hooks.somebody_needed.subscribe()
    }

    /// What was last heard of a turn. `None` unless it runs.
    pub fn turn_signs(&self, turn: RequestId) -> Option<TurnSigns> {
        let noticed = lock(&self.turn_hooks.turns)
            .get(&turn)
            .and_then(Weak::upgrade)?;
        Some(noticed.signs())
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
    state_dir: Option<PathBuf>,
    in_effect: Arc<Mutex<InEffect>>,
    pub(crate) log: HookLog,
    running: TaskTracker,
    silence: Duration,
    /// The turns that run now.
    turns: Arc<Mutex<HashMap<RequestId, Weak<NoticedTurn>>>>,
    /// The chats that will end if nobody uses them.
    idle: Arc<Mutex<HashMap<String, IdleChat>>>,
    /// The chats that have ended, until a turn has started them again.
    over: Arc<Mutex<HashSet<String>>>,
    pub(crate) chat_idle: Duration,
    somebody_needed: watch::Sender<()>,
}

#[derive(Debug)]
struct IdleChat {
    ends_ms: i64,
    end: Payload,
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
            state_dir: settings.state_dir.clone(),
            in_effect: Arc::new(Mutex::new(InEffect {
                hooks: settings.config.hooks.clone(),
                problems: settings.hook_problems(),
            })),
            log: HookLog::default(),
            running: TaskTracker::new(),
            silence: std::env::var("OCEAN_STUCK_SECONDS")
                .ok()
                .and_then(|seconds| seconds.trim().parse().ok())
                .filter(|seconds| *seconds > 0)
                .map_or(SILENCE, Duration::from_secs),
            turns: Arc::default(),
            idle: Arc::default(),
            over: Arc::default(),
            chat_idle: CHAT_IDLE,
            somebody_needed: watch::Sender::default(),
        }
    }

    /// The hooks for a turn that starts now. `Err` says why none can, because one
    /// that must be able to stop it is not in effect.
    pub(crate) async fn for_turn(&self) -> Result<HooksConfig, String> {
        let hooks = self.clone();
        let read = spawn_blocking(move || hooks.read()).await;
        match read {
            Ok((hooks, None)) => Ok(hooks),
            Ok((_, Some(refusal))) => Err(refusal),
            Err(error) => Err(format!("ocean.toml could not be read: {error}")),
        }
    }

    /// [`Self::config`] for a caller that must not wait for a disk.
    pub(crate) async fn now(&self) -> HooksConfig {
        let hooks = self.clone();
        let read = spawn_blocking(move || hooks.config()).await;
        read.unwrap_or_default()
    }

    /// The hooks of the file as it is now, so `ocean hooks add` counts at once.
    /// While it is not TOML, the last ones stay in effect. A new mistake is logged.
    pub(crate) fn config(&self) -> HooksConfig {
        self.read().0
    }

    /// And why no turn can start, if none can.
    fn read(&self) -> (HooksConfig, Option<String>) {
        // This asks the disks of the trusted projects, so nobody may wait for it.
        let now = Settings::load_and_keep(&self.config_dir, self.state_dir.as_deref());
        let mut in_effect = lock(&self.in_effect);
        let problems = now.hook_problems();
        let broken = now.broken();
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
        let refusal = now.refusal();
        if broken.is_none() {
            in_effect.hooks = now.config.hooks;
        }
        in_effect.problems = problems;
        (in_effect.hooks.clone(), refusal)
    }

    /// What was wrong with the hooks, or with the whole file, when it was last read.
    pub(crate) fn problems(&self) -> Vec<SettingsProblem> {
        lock(&self.in_effect).problems.clone()
    }

    fn tell(
        &self,
        event: HookEvent,
        payload: impl FnOnce(&Path) -> anyhow::Result<Payload> + Send + 'static,
    ) {
        // Without a runtime the daemon is on its way out.
        let Ok(runtime) = Handle::try_current() else {
            return;
        };
        let hooks = self.clone();
        let log = self.log.clone();
        let read = move || -> anyhow::Result<_> {
            let config = hooks.config();
            if config.commands_for(event).is_empty() {
                return Ok(None);
            }
            Ok(Some((payload(&hooks.config_dir)?, config)))
        };
        let run = async move {
            let (payload, config) = match spawn_blocking(read).await {
                Ok(Ok(Some(told))) => told,
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(error)) => {
                    let event = event.as_str();
                    tracing::warn!(event, %error, "the hooks could not be told");
                    return;
                }
            };
            let runs = ocean_hooks::run(&config, &payload).await.runs;
            log.note(&payload.about, &runs);
            runs.iter().for_each(warn);
        };
        self.running.spawn_on(run, &runtime);
    }

    /// Note how the latest turn of a saved session ended, and that it ran until
    /// `until_ms`. Its hooks run when the note is dropped.
    pub(crate) fn ended(&self, session: &Session, until_ms: i64) -> Option<Ended> {
        self.note(session, outcome(session)?, until_ms)
    }

    /// The same with another `outcome`, for a turn that ended before.
    pub(crate) fn ended_with(&self, session: &Session, outcome: Outcome) -> Option<Ended> {
        let finished_ms = session.durable_turn.as_ref()?.finished_ms?;
        self.note(session, outcome, finished_ms)
    }

    fn note(&self, session: &Session, outcome: Outcome, until_ms: i64) -> Option<Ended> {
        let duration_ms = duration_ms(session, until_ms)?;
        let news = News::TurnEnd {
            outcome,
            duration_ms,
        };
        Some(Ended {
            hooks: self.clone(),
            payload: Some(Payload::new(news, about(session))),
        })
    }

    /// Tell the `SessionEnd` hooks once nobody has used the chat of `about` for a
    /// while.
    fn idles(&self, about: About) {
        let told = !lock(&self.in_effect)
            .hooks
            .commands_for(HookEvent::SessionEnd)
            .is_empty();
        let Some(runtime) = Handle::try_current().ok().filter(|_| told) else {
            return;
        };
        let id = about.session_id.clone();
        let reason = EndReason::Other;
        let end = Payload::new(News::SessionEnd { reason }, about);
        let ends_ms = ocean_protocol::now_ms() + millis(self.chat_idle);
        lock(&self.idle).insert(id.clone(), IdleChat { ends_ms, end });

        let hooks = self.clone();
        runtime.spawn(async move {
            while let Ok(left @ 1..) = u64::try_from(ends_ms - ocean_protocol::now_ms()) {
                sleep(Duration::from_millis(left).min(LOOK)).await;
            }
            let ended = {
                let mut idle = lock(&hooks.idle);
                // A turn since then has a wait of its own.
                let waited = idle.get(&id).is_some_and(|chat| chat.ends_ms == ends_ms);
                waited.then(|| idle.remove(&id)).flatten()
            };
            if let Some(chat) = ended {
                hooks.end(chat);
            }
        });
    }

    fn end(&self, chat: IdleChat) {
        lock(&self.over).insert(chat.end.about.session_id.clone());
        self.tell(HookEvent::SessionEnd, |_| Ok(chat.end));
    }

    /// Somebody uses this chat again. Says whether its end was still to come or to be
    /// told.
    pub(crate) fn goes_on(&self, id: SessionId) -> bool {
        let Some(chat) = lock(&self.idle).remove(&id.to_string()) else {
            return false;
        };
        if chat.ends_ms <= ocean_protocol::now_ms() {
            self.end(chat);
        }
        true
    }

    /// Whether a chat has to start again. Without `known`, it can have ended before the
    /// daemon started or without a hook to tell, and `last_ms`, when something was last
    /// said in it, decides. It has to until [`Self::started`]: a turn can fail before a
    /// model gets to know what the hooks say.
    pub(crate) fn is_over(&self, id: SessionId, known: bool, last_ms: i64) -> bool {
        let id = id.to_string();
        let mut over = lock(&self.over);
        if !known && ocean_protocol::now_ms() - last_ms >= millis(self.chat_idle) {
            over.insert(id.clone());
        }
        over.contains(&id)
    }

    /// A turn starts in this chat, and its hooks have been told.
    pub(crate) fn started(&self, id: SessionId) {
        lock(&self.over).remove(&id.to_string());
    }

    pub(crate) fn notices(
        &self,
        turn: RequestId,
        session_id: SessionId,
        silence: Duration,
    ) -> TurnNotices {
        let noticed = Arc::new(NoticedTurn {
            hooks: self.clone(),
            turn,
            session_id,
            silence,
            heard: Mutex::new(Heard {
                at: Instant::now(),
                at_ms: ocean_protocol::now_ms(),
                asking: 0,
                waits_for_disk: false,
                calls: Vec::new(),
            }),
            silence_told: AtomicBool::new(false),
        });
        lock(&self.turns).insert(turn, Arc::downgrade(&noticed));
        TurnNotices(noticed)
    }
}

fn millis(time: Duration) -> i64 {
    i64::try_from(time.as_millis()).unwrap_or(i64::MAX)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct Ended {
    hooks: TurnHooks,
    payload: Option<Payload>,
}

impl Ended {
    /// The work is not over, so nobody is told.
    pub(crate) fn withdraw(&mut self) {
        self.payload = None;
    }
}

impl Drop for Ended {
    fn drop(&mut self) {
        if let Some(payload) = self.payload.take() {
            self.hooks.idles(payload.about.clone());
            self.hooks.tell(HookEvent::TurnEnd, |_| Ok(payload));
        }
    }
}

pub(crate) fn outcome(session: &Session) -> Option<Outcome> {
    let status = session.last_turn_status.as_deref()?;
    // A stopped turn is saved as a failed one.
    if status == "failed" && session.last_turn_error.as_deref() == Some("cancelled") {
        return Some(Outcome::Cancelled);
    }
    let mut outcomes = Outcome::ALL.iter().copied();
    outcomes.find(|outcome| outcome.as_str() == status)
}

/// How long the latest turn of a session had run at `until_ms`.
fn duration_ms(session: &Session, until_ms: i64) -> Option<u64> {
    let turn = session.durable_turn.as_ref()?;
    Some(u64::try_from(until_ms - turn.started_ms).unwrap_or_default())
}

/// Where a session is, with its latest turn.
pub(crate) fn about(session: &Session) -> About {
    let turn = session.durable_turn.as_ref();
    let folder = [
        turn.and_then(|turn| turn.cwd.as_ref()),
        session.cwd.as_ref(),
        session.workspace_root.as_ref(),
    ];
    let cwd = folder.into_iter().flatten().next().cloned();
    let cwd = cwd.unwrap_or_default();
    let messages = session::count_real_user_messages(&session.messages);
    let kind = classify_session(session.client_type.as_deref(), messages, &cwd).kind;
    About {
        cwd,
        session_id: session.id.to_string(),
        session_title: session::session_display_title(session),
        turn_id: turn.map_or_else(String::new, |turn| turn.request_id.to_string()),
        client_type: session.client_type.clone(),
        kind,
        agent: turn.and_then(|turn| turn.agent.clone()),
        model: session
            .effective_model
            .as_ref()
            .unwrap_or(&session.model)
            .clone(),
        permission_mode: None,
    }
}

/// Hears one turn, and tells the `Notification` hooks when it needs a person.
/// Clones are about the same turn.
#[derive(Debug, Clone)]
pub struct TurnNotices(Arc<NoticedTurn>);

#[derive(Debug)]
struct NoticedTurn {
    hooks: TurnHooks,
    turn: RequestId,
    session_id: SessionId,
    silence: Duration,
    heard: Mutex<Heard>,
    silence_told: AtomicBool,
}

/// What a turn is doing, as far as it was heard.
#[derive(Debug)]
struct Heard {
    /// When the last sign of life came: any event of the turn, or an answer to
    /// it.
    at: Instant,
    at_ms: i64,
    /// How many tools wait for a permission now.
    asking: usize,
    waits_for_disk: bool,
    /// The tools at work, the last one to start at the end.
    calls: Vec<Call>,
}

#[derive(Debug)]
struct Call {
    id: String,
    tool: String,
    since_ms: i64,
}

/// What a running turn is doing, for a list of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnSigns {
    pub last_heard_ms: i64,
    /// The tool at work. The last one to start, if there are several.
    pub tool: Option<String>,
    /// The id of the call that waits for the answer to a form or a choice, and
    /// since when.
    pub question: Option<(String, i64)>,
    /// The disk with its folder does not answer, and it goes on when that does.
    pub waits_for_disk: bool,
    /// See [`SILENCE`].
    pub silent: bool,
}

/// A question that is open until this is dropped.
#[derive(Debug)]
pub struct Asking(TurnNotices);

impl Drop for Asking {
    fn drop(&mut self) {
        let mut heard = lock(&self.0 .0.heard);
        heard.asking -= 1;
        heard.sign();
    }
}

/// The disk with the folder of a turn does not answer until this is dropped.
struct SilentDisk<'t>(&'t TurnNotices);

impl<'t> SilentDisk<'t> {
    fn of(turn: &'t TurnNotices) -> Self {
        lock(&turn.0.heard).waits_for_disk = true;
        Self(turn)
    }
}

impl Drop for SilentDisk<'_> {
    fn drop(&mut self) {
        let mut heard = lock(&self.0 .0.heard);
        heard.waits_for_disk = false;
        heard.sign();
    }
}

impl Drop for NoticedTurn {
    fn drop(&mut self) {
        let mut turns = lock(&self.hooks.turns);
        // A caller may have used the id again for a turn that still runs.
        if turns
            .get(&self.turn)
            .is_some_and(|turn| turn.strong_count() == 0)
        {
            turns.remove(&self.turn);
        }
    }
}

impl Heard {
    fn sign(&mut self) {
        self.at = Instant::now();
        self.at_ms = ocean_protocol::now_ms();
    }

    fn question(&self) -> Option<&Call> {
        self.calls.iter().find(|call| call.tool == QUESTION_TOOL)
    }

    fn waits_for_a_person(&self) -> bool {
        self.asking > 0 || self.question().is_some()
    }

    /// The silence that counts at the moment.
    fn limit(&self, silence: Duration) -> Duration {
        if self.calls.is_empty() {
            silence
        } else {
            silence * TOOL_PATIENCE
        }
    }

    fn is_silent(&self, silence: Duration) -> bool {
        !self.waits_for_a_person() && self.at.elapsed() >= self.limit(silence)
    }
}

impl NoticedTurn {
    fn signs(&self) -> TurnSigns {
        let heard = lock(&self.heard);
        TurnSigns {
            last_heard_ms: heard.at_ms,
            tool: heard.calls.last().map(|call| call.tool.clone()),
            question: heard
                .question()
                .map(|call| (call.id.clone(), call.since_ms)),
            waits_for_disk: heard.waits_for_disk,
            silent: heard.is_silent(self.silence),
        }
    }
}

impl TurnNotices {
    /// A tool waits until somebody allows it. While it does, the turn's silence
    /// is no news.
    pub fn ask_permission(&self) -> Asking {
        lock(&self.0.heard).asking += 1;
        self.tell(Waiting::PermissionPrompt);
        Asking(self.clone())
    }

    fn tell(&self, notification_type: Waiting) {
        self.0.hooks.somebody_needed.send_replace(());
        let id = self.0.session_id;
        let now = ocean_protocol::now_ms();
        self.0.hooks.tell(HookEvent::Notification, move |dir| {
            let session = session::load_resumable(dir, id)?;
            let session = session.with_context(|| format!("session {id} is gone"))?;
            let duration_ms = duration_ms(&session, now);
            let news = News::Notification {
                notification_type,
                duration_ms: duration_ms.with_context(|| format!("session {id} has no turn"))?,
            };
            Ok(Payload::new(news, about(&session)))
        });
    }

    fn heard(&self, event: &AgentEvent) {
        let mut heard = lock(&self.0.heard);
        heard.sign();
        match event {
            AgentEvent::ToolExecutionStart {
                tool_call_id,
                tool_name,
                ..
            } => {
                let since_ms = heard.at_ms;
                heard.calls.push(Call {
                    id: tool_call_id.clone(),
                    tool: tool_name.clone(),
                    since_ms,
                });
                drop(heard);
                if tool_name == QUESTION_TOOL {
                    self.tell(Waiting::Question);
                }
            }
            AgentEvent::ToolExecutionEnd { tool_call_id, .. } => {
                heard.calls.retain(|call| call.id != *tool_call_id);
            }
            _ => {}
        }
    }

    /// How long to wait for an event before [`Self::notice_silence`].
    fn patience(&self) -> Duration {
        let heard = lock(&self.0.heard);
        let limit = heard.limit(self.0.silence);
        if heard.waits_for_a_person() || self.0.silence_told.load(SeqCst) {
            limit
        } else {
            limit.saturating_sub(heard.at.elapsed())
        }
    }

    fn notice_silence(&self) {
        let silent = lock(&self.0.heard).is_silent(self.0.silence);
        if silent && !self.0.silence_told.swap(true, SeqCst) {
            self.tell(Waiting::Silent);
        }
    }
}

/// Listen to a turn while it waits for its disk, which makes no events. Drop this when the
/// wait is over.
pub(crate) async fn notice_silent_disk(notices: Option<&TurnNotices>) -> Infallible {
    let Some(notices) = notices else {
        return pending().await;
    };
    let _waits = SilentDisk::of(notices);
    loop {
        sleep(notices.patience()).await;
        notices.notice_silence();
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
        match timeout(notices.patience(), events.recv()).await {
            Ok(Some(event)) => {
                notices.heard(&event);
                return Some(event);
            }
            Ok(None) => {
                // This try of the turn is over, and its tools with it.
                lock(&notices.0.heard).calls.clear();
                return None;
            }
            Err(_) => notices.notice_silence(),
        }
    }
}
