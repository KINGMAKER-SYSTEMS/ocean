//! The hooks that a turn waits for. They are those of `ocean.toml` as it was when the
//! turn started, for all of the turn: a turn that moves to another model tells them
//! nothing twice.

use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, PoisonError,
    },
    time::Instant,
};

use anyhow::Context as _;
use ocean_agent_sdk::turn_notes::hook_context;
use ocean_core::{classify_session, PermissionMode, RequestId, SessionId};
use ocean_hooks::{
    cut,
    payload::{About, News, Payload, Source, ToolUse, Trigger},
    HookEvent, HookRun, HooksConfig, OnFailure, RunResult, Verdict,
};
use ocean_protocol::{Content, Message};
use ocean_runtime::{
    claude_code_inputs, claude_code_name, AgentError, AgentEvent, BeforeTool, HookedCall,
    HookedResult, ToolHooks,
};
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use crate::{
    hook_log::{warn, HookLog},
    session::{self, Session},
    AgentRuntime, PromptControl, PromptRequest,
};

/// How much of what a tool gave back a hook reads, in bytes.
const MAX_RESPONSE: usize = 64 * 1024;

/// A hook kept the turn from starting.
#[derive(Debug)]
pub(crate) struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "This message did not go to the model. {}", self.0)
    }
}

impl std::error::Error for Refused {}

#[derive(Debug)]
pub(crate) struct StepHooks {
    config: HooksConfig,
    about: About,
    /// The model of the route that the turn is on now.
    model: Mutex<String>,
    started: Instant,
    cancel: CancellationToken,
    /// What the user message of the turn has to say for the hooks.
    context: Mutex<String>,
    /// What went wrong, each thing once, for whoever started the turn.
    reports: Mutex<Vec<String>>,
    log: HookLog,
    /// Shows the turn to everybody who follows it.
    events: Option<UnboundedSender<AgentEvent>>,
    /// The problems that were told already, as runs without a subject and a length.
    known: Mutex<Vec<HookRun>>,
    /// What everybody was shown and the session does not have yet.
    lines: Mutex<Vec<String>>,
    /// A hook did not let the turn stop.
    went_on: AtomicBool,
}

fn take<T: Default>(mutex: &Mutex<T>) -> T {
    std::mem::take(&mut *mutex.lock().unwrap_or_else(PoisonError::into_inner))
}

impl StepHooks {
    fn new(
        config: HooksConfig,
        about: About,
        cancel: CancellationToken,
        log: HookLog,
        events: Option<UnboundedSender<AgentEvent>>,
    ) -> Self {
        Self {
            config,
            model: Mutex::new(about.model.clone()),
            about,
            started: Instant::now(),
            cancel,
            context: Mutex::default(),
            reports: Mutex::default(),
            log,
            events,
            known: Mutex::default(),
            lines: Mutex::default(),
            went_on: AtomicBool::new(false),
        }
    }

    fn listen(&self, event: HookEvent) -> bool {
        !self.config.commands_for(event).is_empty()
    }

    /// Whether to put this on a run, which tells it every call.
    pub(crate) fn listen_to_tools(&self) -> bool {
        [
            HookEvent::PreToolUse,
            HookEvent::PostToolUse,
            HookEvent::PostToolUseFailure,
        ]
        .into_iter()
        .any(|event| self.listen(event))
    }

    /// Whether a hook of this chat is asked before the agent reads a file.
    pub(crate) async fn check_reads(&self) -> bool {
        let call = ToolUse {
            tool_name: claude_code_name("read").to_owned(),
            tool_input: Value::Null,
            tool_use_id: String::new(),
            own_name: "read".to_owned(),
        };
        let read = Payload::new(News::PreToolUse { call }, self.about.clone());
        for hook in self.config.commands_for(HookEvent::PreToolUse) {
            if hook.wants(&read).await {
                return true;
            }
        }
        false
    }

    pub(crate) fn listen_to_stop(&self) -> bool {
        self.listen(HookEvent::Stop)
    }

    pub(crate) fn runs_on(&self, model: &str) {
        *self.model.lock().unwrap_or_else(PoisonError::into_inner) = model.to_owned();
    }

    /// Run the hooks that are for this. `None` when the turn was stopped, which ends
    /// them.
    async fn tell(&self, news: News) -> Option<Verdict> {
        let event = news.event();
        if !self.listen(event) {
            return Some(Verdict::default());
        }
        let mut about = self.about.clone();
        about.model = self
            .model
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let payload = Payload::new(news, about);
        let verdict = tokio::select! {
            biased;
            () = self.cancel.cancelled() => return None,
            verdict = ocean_hooks::run(&self.config, &payload) => verdict,
        };
        self.log.note(&self.about, &verdict.runs);
        for run in &verdict.runs {
            self.show(run);
        }
        for report in &verdict.reports {
            self.report(report);
        }
        Some(verdict)
    }

    /// Tell everybody what a hook stopped, and a problem with it once. A hook that
    /// fails for one tool fails for all of them.
    fn show(&self, run: &HookRun) {
        let is_problem = run.failure.is_some() || !run.ignored.is_empty();
        let is_new = is_problem && {
            let problem = HookRun {
                subject: None,
                took_ms: 0,
                ..run.clone()
            };
            let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
            let is_new = !known.contains(&problem);
            if is_new {
                known.push(problem);
            }
            is_new
        };
        if is_new {
            warn(run);
        }
        let notice = run
            .notice()
            .filter(|_| is_new || run.result == RunResult::Blocked);
        let Some(message) = notice else { return };
        let mut lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        lines.push(message.clone());
        if let Some(events) = &self.events {
            let _ = events.send(AgentEvent::HookRan {
                session_id: Some(self.about.session_id.clone()),
                hook: run.hook.clone(),
                event: run.event.as_str().into(),
                result: run.result.as_str().into(),
                message,
            });
        }
    }

    fn report(&self, report: &str) {
        let mut reports = self.reports.lock().unwrap_or_else(PoisonError::into_inner);
        if !reports.iter().any(|known| known == report) {
            reports.push(report.to_owned());
        }
    }

    /// The lines that the session has to keep now, so that the chat has them when it is
    /// opened again.
    pub(crate) fn take_lines(&self) -> Vec<String> {
        take(&self.lines)
    }

    /// The reports so far, as lines for the output of the turn.
    pub(crate) fn take_reports(&self) -> String {
        let reports = take(&self.reports);
        reports.iter().map(|it| format!("{it}\n")).collect()
    }

    /// Tell the hooks that a turn starts, before any model gets to know it. `source`
    /// is there when the chat starts as well, and `outside` names a program that will
    /// run the turn with tools of its own. Without a `prompt` nobody has written one that
    /// is to be checked: Ocean woke the chat, or the turn goes on after a wait, with a
    /// message that the hooks know and without a `source`.
    pub(crate) async fn open_turn(
        &self,
        source: Option<Source>,
        prompt: Option<&str>,
        outside: Option<&str>,
    ) -> anyhow::Result<()> {
        if let Some(program) = outside {
            for (label, hook) in self.config.labelled(HookEvent::PreToolUse) {
                let is_strict = hook.on_failure == OnFailure::Block && hook.native.is_none();
                if is_strict && hook.covers(&self.about).await {
                    return Err(Refused(format!(
                        "The hook `{label}` has to check every tool, but {program} runs tools \
                         that Ocean does not see. Choose another model, or set native = \
                         \"allow\" for the hook."
                    ))
                    .into());
                }
            }
        }

        let mut context = Vec::new();
        if let Some(source) = source {
            let news = News::SessionStart { source };
            let start = self.tell(news).await.ok_or(AgentError::Cancelled)?;
            if let Some(reason) = start.block {
                self.report(&reason);
            }
            context.extend(start.context);
        }
        if let Some(prompt) = prompt {
            let news = News::UserPromptSubmit {
                prompt: prompt.to_owned(),
            };
            let submit = self.tell(news).await.ok_or(AgentError::Cancelled)?;
            if let Some(reason) = submit.block {
                return Err(Refused(reason).into());
            }
            context.extend(submit.context);
        }
        *self.context.lock().unwrap_or_else(PoisonError::into_inner) = hook_context(&context);
        Ok(())
    }

    /// What the hooks add to the message that starts the turn, once.
    pub(crate) fn take_context(&self) -> String {
        take(&self.context)
    }

    /// Whether a hook does not let the turn stop. The next message then has its reason.
    pub(crate) async fn goes_on(&self, active: bool, last_message: &str) -> bool {
        let news = News::Stop {
            stop_hook_active: active,
            last_assistant_message: last_message.to_owned(),
            duration_ms: millis(self.started.elapsed()),
        };
        let Some(reason) = self.tell(news).await.and_then(|verdict| verdict.block) else {
            return false;
        };
        let reason = format!("The turn goes on, because a hook of the owner says:\n{reason}");
        *self.context.lock().unwrap_or_else(PoisonError::into_inner) = hook_context(&[reason]);
        self.went_on.store(true, Ordering::Relaxed);
        true
    }

    /// Whether the turn goes on for a hook, without a word from the person.
    pub(crate) fn went_on(&self) -> bool {
        self.went_on.load(Ordering::Relaxed)
    }

    /// The call as each file that it changes shows it.
    fn uses(&self, call: HookedCall<'_>) -> impl Iterator<Item = ToolUse> {
        let inputs = claude_code_inputs(call.name, call.args, Path::new(&self.about.cwd));
        let (id, name) = (call.id.to_owned(), call.name.to_owned());
        inputs.into_iter().map(move |tool_input| ToolUse {
            tool_name: claude_code_name(&name).to_owned(),
            tool_input,
            tool_use_id: id.clone(),
            own_name: name.clone(),
        })
    }
}

#[async_trait::async_trait]
impl ToolHooks for StepHooks {
    async fn before(&self, call: HookedCall<'_>) -> BeforeTool {
        let mut before = BeforeTool::default();
        if !self.listen(HookEvent::PreToolUse) {
            return before;
        }
        let mut context = Vec::new();
        for call in self.uses(call) {
            let Some(verdict) = self.tell(News::PreToolUse { call }).await else {
                before.refusal = Some("the turn was stopped".into());
                return before;
            };
            context.extend(verdict.context);
            before.ask = before.ask.or(verdict.ask);
            if verdict.block.is_some() {
                before.refusal = verdict.block;
                return before;
            }
        }
        before.context = beside_result(&context);
        before
    }

    async fn after(&self, call: HookedCall<'_>, result: HookedResult<'_>) -> Option<String> {
        let event = match result.is_error {
            true => HookEvent::PostToolUseFailure,
            false => HookEvent::PostToolUse,
        };
        if !self.listen(event) {
            return None;
        }
        let duration_ms = millis(result.took);
        let text = cut(&text_of(result.content), MAX_RESPONSE);
        let mut context = Vec::new();
        for call in self.uses(call) {
            let news = match event {
                HookEvent::PostToolUseFailure => News::PostToolUseFailure {
                    call,
                    error: text.clone(),
                    duration_ms,
                },
                _ => News::PostToolUse {
                    tool_response: response(&call, &text),
                    call,
                    duration_ms,
                },
            };
            let verdict = self.tell(news).await?;
            context.extend(verdict.block.into_iter().chain(verdict.context));
        }
        beside_result(&context)
    }
}

fn beside_result(context: &[String]) -> Option<String> {
    let text = hook_context(context);
    (!text.is_empty()).then(|| text.trim_end().to_owned())
}

/// The fields that scripts read from a command, and the text of any other tool.
fn response(call: &ToolUse, text: &str) -> Value {
    match call.tool_name.as_str() {
        "Bash" => json!({"stdout": text, "stderr": "", "interrupted": false, "isImage": false}),
        _ => text.into(),
    }
}

fn text_of(content: &[Content]) -> String {
    let texts: Vec<_> = content
        .iter()
        .map(|part| part.as_text().unwrap_or("[image]"))
        .collect();
    texts.join("\n")
}

fn millis(time: std::time::Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

/// When something was last said in a chat.
fn last_said_ms(session: &Session) -> Option<i64> {
    let times = session.messages.iter().map(|message| match message {
        Message::User { timestamp, .. } => *timestamp,
        Message::Assistant(message) => message.timestamp,
        Message::ToolResult(message) => message.timestamp,
    });
    times.max()
}

impl AgentRuntime {
    /// The hooks for the turn that starts now, and how its chat starts if it does.
    /// `Err` says why no turn can start.
    pub(crate) async fn step_hooks(
        &self,
        req: &PromptRequest,
        turn: RequestId,
        id: SessionId,
        control: &PromptControl,
    ) -> Result<Option<(StepHooks, Option<Source>)>, String> {
        let known = self.turn_hooks.goes_on(id);
        let config = self.turn_hooks.for_turn().await?;
        let waits =
            |event: &HookEvent| !event.only_tells() && !config.commands_for(*event).is_empty();
        if !HookEvent::ALL.iter().any(waits) {
            return Ok(None);
        }
        // A session that cannot be read refuses the turn elsewhere, in better words.
        let session = session::load_resumable(&self.config_dir, id).ok().flatten();
        let session = session.as_ref();
        let last_said = session.and_then(last_said_ms);
        let source = match last_said {
            None => Some(Source::Startup),
            Some(last) => {
                let over = self.turn_hooks.is_over(id, known, last);
                over.then_some(Source::Resume)
            }
        };

        let client_type = req.client_type.clone();
        let client_type =
            client_type.or_else(|| session.and_then(|session| session.client_type.clone()));
        let messages = session.map_or(0, |session| {
            session::count_real_user_messages(&session.messages)
        });
        // With the one that starts the turn.
        let kind = classify_session(client_type.as_deref(), messages + 1, &req.cwd).kind;
        let agent = control.agent_name.clone().or_else(|| {
            let turn = session.and_then(|session| session.durable_turn.as_ref());
            turn.and_then(|turn| turn.agent.clone())
        });
        let mode = control.permission_mode.map(|mode| match mode {
            PermissionMode::SkipAll => "bypassPermissions",
            // Claude Code sends this for its manual mode as well.
            PermissionMode::Automatic | PermissionMode::Manual => "default",
        });
        let about = About {
            cwd: req.cwd.clone(),
            session_id: id.to_string(),
            session_title: session.map_or_else(String::new, session::session_display_title),
            turn_id: turn.to_string(),
            client_type,
            kind,
            agent,
            model: String::new(),
            permission_mode: mode.map(str::to_owned),
        };
        let cancel = control.cancel.clone().unwrap_or_default();
        let log = self.turn_hooks.log.clone();
        let hooks = StepHooks::new(config, about, cancel, log, control.event_sink.clone());
        Ok(Some((hooks, source)))
    }

    /// Ask the hooks about a summary of the older messages, which takes the place of
    /// them for the model. `Ok` has what they want from it and a line about each that
    /// failed, `Err` why there is none.
    pub(crate) async fn before_summary(
        &self,
        session: &Session,
    ) -> Result<(String, String), String> {
        let config = self.turn_hooks.for_turn().await?;
        if config.commands_for(HookEvent::PreCompact).is_empty() {
            return Ok(Default::default());
        }
        let about = crate::turn_hooks::about(session);
        let log = self.turn_hooks.log.clone();
        let hooks = StepHooks::new(config, about, CancellationToken::new(), log, None);
        let trigger = Trigger::Manual;
        let verdict = hooks.tell(News::PreCompact { trigger }).await;
        let verdict = verdict.unwrap_or_default();
        if let Some(reason) = verdict.block {
            return Err(reason);
        }
        let notices: Vec<_> = verdict.runs.iter().filter_map(HookRun::notice).collect();
        Ok((verdict.context.join("\n\n"), notices.join("\n")))
    }

    /// Keep what the last hooks of a turn showed, which has no later message to stand
    /// before.
    pub(crate) fn keep_last_lines(&self, id: SessionId, hooks: &StepHooks) {
        let lines = hooks.take_lines();
        if lines.is_empty() {
            return;
        }
        let kept = session::load_resumable(&self.config_dir, id).and_then(|session| {
            let mut session = session.context("the session is gone")?;
            lines.into_iter().for_each(|line| session.add_notice(line));
            session::save(&self.config_dir, &session)
        });
        if let Err(error) = kept {
            tracing::warn!(session_id = %id, %error, "a line about a hook was not saved");
        }
    }

    /// The last thing the model said in a chat.
    pub(crate) fn last_reply(&self, id: SessionId) -> String {
        let session = session::load_resumable(&self.config_dir, id)
            .and_then(|session| session.context("the session is gone"));
        session
            .ok()
            .and_then(|session| crate::last_assistant_text(&session.messages))
            .unwrap_or_default()
    }
}
