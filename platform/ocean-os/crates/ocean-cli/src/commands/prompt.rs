//! `ocean prompt`: one turn, with its permission questions answered here.

use std::{
    collections::{HashSet, VecDeque},
    future::Future,
    io::{IsTerminal, Write},
    pin::pin,
    time::Duration,
};

use anyhow::Context;
use clap::ValueEnum;
use ocean_agent_sdk::{AgentSessionId, AgentTurnId, AgentTurnRequest, OnRestart};
use ocean_core::{
    permission_details, PermissionControlResponse, PermissionDecision, PermissionDecisionRequest,
    PermissionDetail, PermissionId, SessionDetail,
};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::{
    once::{self, Message, TurnResult},
    resolve_cwd, Daemon,
};

#[derive(Debug, clap::Args)]
pub struct Args {
    prompt: Vec<String>,
    /// The same as `--permission-mode allow`, unless that option says
    /// something else.
    #[arg(long)]
    yolo: bool,
    /// How to answer gated tool calls. Falls back to the
    /// `OCEAN_CLI_PERMISSION` env var, then defaults to `prompt`
    /// (interactive-or-deny). Non-interactive default is DENY — never a
    /// silent allow. `allow` does not cover a call that needs a person: it
    /// is asked in a TTY and denied without one.
    #[arg(long, value_enum)]
    permission_mode: Option<PermissionMode>,
    #[arg(long)]
    max_turns: Option<u32>,
}

pub(crate) async fn run(daemon: &Daemon<'_>, args: Args) -> anyhow::Result<()> {
    let Args {
        prompt,
        yolo,
        permission_mode,
        max_turns,
    } = args;
    let prompt = prompt.join(" ");
    anyhow::ensure!(!prompt.trim().is_empty(), "prompt required");
    let mode = permission_mode
        .or(yolo.then_some(PermissionMode::Allow))
        .or_else(permission_mode_from_env)
        .unwrap_or_default();

    let id = AgentTurnId::new_v4();
    // OCEAN-185 (P0): the per-turn permission secret. It rides the turn body and
    // is replayed on every decision POST; the daemon binds the gate to it and never
    // broadcasts it on /v1/events, so a localhost page that sniffs the
    // permission_id can't approve our gated tools.
    let decision_token = ocean_core::mint_decision_token();
    let request = AgentTurnRequest {
        // Named here, so that a restart can start a turn whose session is not
        // there yet.
        session_id: Some(AgentSessionId::new_v4()),
        create_if_missing: true,
        message_id: Some(id),
        on_restart: Some(OnRestart::Resume),
        prompt,
        max_turns,
        cwd: resolve_cwd(daemon.project),
        client_type: Some("cli".into()),
        decision_token: Some(decision_token.clone()),
        ..Default::default()
    };
    let approvals = Approvals {
        daemon,
        decision_token,
        mode,
        // A question goes to stderr and its answer comes from stdin. Unless
        // both are a terminal (piped/CI) nobody can see and answer it, so it
        // falls back to the policy default (DENY unless --yolo or an allow
        // mode was given).
        is_tty: std::io::stdin().is_terminal() && std::io::stderr().is_terminal(),
    };
    let message = tokio::select! {
        message = run_turn(daemon, &request, id, &approvals) => message?,
        code = told_to_stop() => {
            cancel(daemon, id).await;
            std::process::exit(code);
        }
    };

    let session = once::session(&daemon.client, daemon.base, message.session_id).await;
    if let Err(error) = &session {
        if message.is_cut() {
            eprintln!(
                "[ocean-rs] the whole text is in session {}, which cannot be read: {error}",
                message.session_id
            );
        }
    }
    let session = session.ok();
    let mut ended = Ended::of(&message, session.as_ref());
    eprint!("{}", ended.steps);
    if message.went_on_unapproved(session.as_ref()) {
        eprintln!("[ocean-rs] {UNAPPROVED}");
        // A script that allowed these calls counts on them.
        if mode == PermissionMode::Allow {
            ended.failure.get_or_insert_with(|| UNAPPROVED.into());
        }
    }
    print!("{}", ended.text);
    eprintln!("{}", usage_footer(&ended));
    // Print output above before failing so it isn't lost.
    ended.check()
}

const UNAPPROVED: &str = "a restart of Ocean interrupted the turn, and calls that needed an \
                          approval after that were denied. Check what is left to do";

/// Start the turn and follow it to its end.
async fn run_turn(
    daemon: &Daemon<'_>,
    request: &AgentTurnRequest,
    id: AgentTurnId,
    approvals: &Approvals<'_>,
) -> anyhow::Result<Message> {
    let on_retry = |attempt, total| {
        eprintln!("[ocean-rs] no answer from Ocean, trying again ({attempt} of {total})");
    };
    once::send(&daemon.client, daemon.base, request, on_retry).await?;
    approvals.follow(id).await
}

/// Wait for a signal that ends a command, and return its exit code. One that the
/// command was started to ignore, as `nohup` does, stays ignored.
async fn told_to_stop() -> i32 {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let wait_for = async |kind: SignalKind| {
            if !is_ignored(kind) {
                if let Ok(mut signals) = signal(kind) {
                    signals.recv().await;
                    return 128 + kind.as_raw_value();
                }
            }
            std::future::pending().await
        };
        tokio::select! {
            code = wait_for(SignalKind::interrupt()) => code,
            code = wait_for(SignalKind::terminate()) => code,
            code = wait_for(SignalKind::hangup()) => code,
        }
    }
    #[cfg(not(unix))]
    {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
        130
    }
}

#[cfg(unix)]
fn is_ignored(kind: tokio::signal::unix::SignalKind) -> bool {
    let mut action = std::mem::MaybeUninit::<libc::sigaction>::uninit();
    // SAFETY: without a new action the call changes nothing, and it fills
    // `action` when it succeeds.
    unsafe {
        libc::sigaction(kind.as_raw_value(), std::ptr::null(), action.as_mut_ptr()) == 0
            && action.assume_init().sa_sigaction == libc::SIG_IGN
    }
}

/// Nobody waits for the turn any more, so it ends too.
async fn cancel(daemon: &Daemon<'_>, id: AgentTurnId) {
    let cancel = daemon
        .client
        .post(format!("{}/v1/requests/{id}/cancel", daemon.base))
        .timeout(Duration::from_secs(5));
    if let Err(error) = cancel.send().await {
        eprintln!("[ocean-rs] the turn {id} may still run, Ocean could not be told: {error}");
    }
}

/// How the turn ended, as the command prints it.
#[derive(Default)]
struct Ended {
    /// The tools that ran, one line for each start and end.
    steps: String,
    text: String,
    result: TurnResult,
    failure: Option<String>,
}

impl Ended {
    /// The session was made for this turn, so all its steps belong to it.
    fn of(message: &Message, session: Option<&SessionDetail>) -> Self {
        let mut ended = Self::default();
        if let Some(result) = &message.result {
            ended.text = result.text.clone();
            ended.result = result.clone();
        } else {
            let why = message.reason.as_ref().unwrap_or(&message.state);
            ended.result.stop_reason = why.clone();
        }
        if message.state != "done" {
            let error = message.result.as_ref().and_then(|it| it.error.clone());
            let error = error.or_else(|| message.reason.clone());
            ended.failure = Some(error.unwrap_or_else(|| message.state.clone()));
        }
        let Some(session) = session else {
            return ended;
        };
        for step in &session.tool_context {
            let name = &step.tool_name;
            ended.steps += &match (&step.arguments, step.is_error) {
                (Some(args), _) => format!("→ {name}({args})\n"),
                (None, Some(true)) => format!("← {name} error\n"),
                (None, _) => format!("← {name} ok\n"),
            };
        }
        let whole = message.text_in(session);
        // A long session can have lost its beginning.
        if message.is_cut() && whole.len() > ended.text.len() {
            ended.text = whole;
        }
        ended
    }

    fn check(&self) -> anyhow::Result<()> {
        match &self.failure {
            Some(why) => anyhow::bail!("daemon reported error: {why}"),
            None => Ok(()),
        }
    }
}

/// How the CLI answers a daemon `PermissionRequest`. No mode allows a call that
/// needs a person who saw its details.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
#[value(rename_all = "lower")]
pub enum PermissionMode {
    /// Prompt interactively if stdin and stderr are both a TTY; otherwise DENY
    /// (safe default).
    #[default]
    Prompt,
    /// Auto-allow gated tool calls for the rest of the run (allow_session). A
    /// call that needs a person is still asked in a TTY and denied without one.
    Allow,
    /// Auto-deny every gated tool call.
    Deny,
}

/// Parse `OCEAN_CLI_PERMISSION` into a [`PermissionMode`]. Unknown values fall
/// back to `Prompt` (the safe interactive-or-deny default).
fn permission_mode_from_env() -> Option<PermissionMode> {
    let raw = std::env::var("OCEAN_CLI_PERMISSION").ok()?;
    match raw.trim().to_ascii_lowercase().as_str() {
        "prompt" => Some(PermissionMode::Prompt),
        "allow" => Some(PermissionMode::Allow),
        "deny" => Some(PermissionMode::Deny),
        _ => None,
    }
}

/// The pure policy core (unit-tested): given the configured mode, whether an
/// operator is at a TTY, and whether the call needs a person, decide how a gated
/// tool call resolves WITHOUT any interactive prompt.
///
/// `None` means "ask the operator" (handled by the caller, which reads stdin).
/// Every other path resolves deterministically here:
/// - `Deny`                         -> Deny
/// - `Allow`, no person needed      -> AllowSession
/// - anything else without a TTY    -> Deny   (never silent-allow)
fn resolve_permission(
    mode: PermissionMode,
    is_tty: bool,
    person_required: bool,
) -> Option<PermissionDecision> {
    let why = match mode {
        PermissionMode::Deny => "denied by --permission-mode deny",
        PermissionMode::Allow if !person_required => return Some(PermissionDecision::AllowSession),
        _ if is_tty => return None,
        _ if person_required => {
            "only a person who saw its details can allow this call; run interactively"
        }
        _ => {
            "no approval path in non-interactive mode; pass --permission-mode allow or run interactively"
        }
    };
    Some(PermissionDecision::Deny {
        reason: Some(why.into()),
    })
}

/// Build the trailing footer line printed after a prompt's output.
/// Mirrors the existing `[ocean-rs: ...]` style and always reports token
/// usage so operators have cost visibility (zeros included when the provider
/// reported none).
fn usage_footer(ended: &Ended) -> String {
    let ok = ended.failure.is_none();
    let TurnResult {
        wall_ms,
        stop_reason,
        usage: u,
        ..
    } = &ended.result;
    format!(
        "\n[ocean-rs: ok={ok} wall={wall_ms}ms code={} stop_reason={stop_reason} rss=daemon tokens: in={} out={} cache_read={} cache_write={} total={}]",
        i32::from(!ok), u.input, u.output, u.cache_read, u.cache_write, u.total_tokens
    )
}

/// POST a decision to the daemon's `/v1/permissions/{id}/decision` endpoint,
/// releasing the runtime waiter the gated tool call is blocked on.
async fn post_decision(
    client: &reqwest::Client,
    base_url: &str,
    body: &PermissionDecisionRequest,
) -> anyhow::Result<()> {
    let url = format!(
        "{}/v1/permissions/{}/decision",
        base_url.trim_end_matches('/'),
        body.permission_id
    );
    let response = client
        .post(&url)
        .json(body)
        .send()
        .await
        .with_context(|| format!("POST {url}"))?;
    let status = response.status();
    if !status.is_success() {
        let refusal = response.json::<PermissionControlResponse>().await;
        anyhow::bail!(refusal.map_or_else(|_| status.to_string(), |refusal| refusal.message));
    }
    Ok(())
}

/// A call that waits for the operator's answer.
struct Question {
    permission_id: PermissionId,
    tool: String,
    text: String,
    person_required: bool,
}

/// The terminal, which shows one question at a time. A line is read on its own
/// thread, so neither a turn nor a question that ends without an answer waits for
/// a key. A read that is still open then belongs to the next question.
#[derive(Default)]
struct Operator {
    line: Option<oneshot::Receiver<String>>,
}

impl Operator {
    fn ask(&mut self, question: &Question) {
        eprint!("{}", question.text);
        let _ = std::io::stderr().flush();
        // What was typed before the question was on screen does not answer it.
        // SAFETY: tcflush only drops unread terminal input.
        #[cfg(unix)]
        unsafe {
            libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH);
        }
        let reading = |line: &mut oneshot::Receiver<String>| {
            line.try_recv() == Err(oneshot::error::TryRecvError::Empty)
        };
        if self.line.as_mut().is_some_and(reading) {
            return;
        }
        let (tx, rx) = oneshot::channel();
        self.line = Some(rx);
        std::thread::spawn(move || {
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line).is_ok() {
                let _ = tx.send(line);
            }
        });
    }

    /// The answer to the question on screen, once its line is complete.
    async fn answer(&mut self, person_required: bool) -> PermissionDecision {
        let line = match &mut self.line {
            Some(line) => line.await.ok(),
            None => None,
        };
        self.line = None;
        line.map_or_else(
            || PermissionDecision::Deny {
                reason: Some("operator input unavailable".into()),
            },
            |line| operator_answer(&line, person_required),
        )
    }
}

/// The whole call and the choices. The choices say how many lines they are
/// about, so a call too long for the screen does not pass for a short one.
fn operator_question(tool: &str, reason: &str, args: &Value, person_required: bool) -> String {
    let heading = PermissionDetail {
        label: format!("[ocean-rs] tool '{tool}' wants to run"),
        value: reason.to_owned(),
    };
    let details: Vec<String> = permission_details(args)
        .iter()
        .flat_map(PermissionDetail::lines)
        .collect();
    let session = if person_required {
        ""
    } else {
        "allow [s]ession / "
    };
    format!(
        "\n{}\n{}  lines above: {}. [a]llow once / {session}[d]eny (default: deny) > ",
        heading.lines().join("\n"),
        details
            .iter()
            .map(|line| format!("  {line}\n"))
            .collect::<String>(),
        details.len(),
    )
}

/// Default deny on EOF, an empty line, or anything unknown. A call that needs a
/// person is allowed once at a time.
fn operator_answer(line: &str, person_required: bool) -> PermissionDecision {
    match line.trim().to_ascii_lowercase().as_str() {
        "a" | "allow" | "y" | "yes" => PermissionDecision::Allow,
        "s" | "session" if !person_required => PermissionDecision::AllowSession,
        _ => PermissionDecision::Deny {
            reason: Some("denied by operator".into()),
        },
    }
}

/// How the permission questions of the turn are answered.
struct Approvals<'a> {
    daemon: &'a Daemon<'a>,
    /// OCEAN-185: the secret sent with the turn. Each decision POST must replay
    /// it or the daemon rejects it 403.
    decision_token: String,
    mode: PermissionMode,
    is_tty: bool,
}

impl Approvals<'_> {
    /// Follow the turn to its end and answer its questions (TTY prompt or policy
    /// default). While a question waits for the operator the turn is still
    /// watched: a call that the daemon settles by itself takes its question back
    /// and makes way for the next one.
    async fn follow(&self, id: AgentTurnId) -> anyhow::Result<Message> {
        let news = |rev: Option<String>| async move {
            once::news(&self.daemon.client, self.daemon.base, id, rev.as_deref()).await
        };
        let mut operator = Operator::default();
        // The first question is the one on screen.
        let mut questions: VecDeque<Question> = VecDeque::new();
        let mut seen = HashSet::new();
        let mut message = news(None).await?;
        while !message.has_ended() {
            let on_screen = questions.front().map(|question| question.permission_id);
            questions.retain(|question| {
                let id = question.permission_id;
                let waits = message
                    .permissions
                    .iter()
                    .any(|asked| asked.permission_id == id);
                if !waits {
                    eprintln!(
                        "\n[ocean-rs] tool '{}' no longer waits for an answer",
                        question.tool
                    );
                }
                waits
            });
            for asked in &message.permissions {
                let (tool, permission_id) = (&asked.tool, asked.permission_id);
                if !seen.insert(permission_id) {
                    continue;
                }
                match resolve_permission(self.mode, self.is_tty, asked.person_required) {
                    Some(decision) => {
                        if let PermissionDecision::Deny { reason: Some(why) } = &decision {
                            eprintln!("[ocean-rs] tool '{tool}' denied: {why}");
                        }
                        self.decide(permission_id, decision, false).await;
                    }
                    None => questions.push_back(Question {
                        permission_id,
                        text: operator_question(
                            tool,
                            &asked.reason,
                            &asked.args,
                            asked.person_required,
                        ),
                        tool: tool.clone(),
                        person_required: asked.person_required,
                    }),
                }
            }
            if let Some(first) = questions.front() {
                if on_screen != Some(first.permission_id) {
                    operator.ask(first);
                }
            }
            let next = pin!(news(Some(message.rev.clone())));
            message = self
                .answer_until(next, &mut questions, &mut operator)
                .await?;
        }
        Ok(message)
    }

    /// Pass the operator's answers on until there is `news`.
    async fn answer_until<T>(
        &self,
        mut news: impl Future<Output = T> + Unpin,
        questions: &mut VecDeque<Question>,
        operator: &mut Operator,
    ) -> T {
        loop {
            let person_required = questions.front().is_some_and(|q| q.person_required);
            let decision = tokio::select! {
                biased;
                news = &mut news => return news,
                decision = operator.answer(person_required), if !questions.is_empty() => decision,
            };
            if let Some(question) = questions.pop_front() {
                self.decide(question.permission_id, decision, true).await;
            }
            if let Some(next) = questions.front() {
                operator.ask(next);
            }
        }
    }

    async fn decide(
        &self,
        permission_id: PermissionId,
        decision: PermissionDecision,
        by_person: bool,
    ) {
        let body = PermissionDecisionRequest {
            permission_id,
            decision,
            decision_token: Some(self.decision_token.clone()),
            by_person,
        };
        if let Err(err) = post_decision(&self.daemon.client, self.daemon.base, &body).await {
            eprintln!("[ocean-rs] failed to POST permission decision: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ended(fields: Value) -> (Message, SessionDetail) {
        let mut message = json!({
            "rev": "r",
            "state": "done",
            "reason": null,
            "session_id": uuid::Uuid::nil(),
            "attempt": 1,
            "started_ms": 100,
            "finished_ms": 200,
            "permissions": [],
            "result": {
                "text": "out\n",
                "error": null,
                "truncated": false,
                "stop_reason": "completed",
                "model_rounds": 1,
                "usage": {
                    "input": 10,
                    "output": 20,
                    "cache_read": 5,
                    "cache_write": 3,
                    "total_tokens": 38,
                },
                "wall_ms": 1234,
            },
        });
        let entry = |role: &str, timestamp_ms: i64, text: &str| json!({"role": role, "timestamp_ms": timestamp_ms, "text": text});
        let session = json!({
            "id": uuid::Uuid::nil(),
            "created_ms": 0,
            "updated_ms": 0,
            "model": "m",
            "provider": "p",
            "turns": 1,
            "title": "",
            "state": "completed",
            "resumable": true,
            "transcript": [
                entry("assistant", 50, "of an earlier turn"),
                entry("user", 100, "the request"),
                entry("assistant", 110, ""),
                entry("tool", 120, "a tool result"),
                entry("assistant", 130, "The whole"),
                entry("assistant", 200, "answer\n"),
                entry("assistant", 300, "of a later turn"),
            ],
            "tool_context": [
                {"kind": "call", "tool_call_id": "1", "tool_name": "read", "arguments": {"path": "a"}},
                {"kind": "result", "tool_call_id": "1", "tool_name": "read", "is_error": false},
                {"kind": "result", "tool_call_id": "2", "tool_name": "bash", "is_error": true},
            ],
        });
        let Value::Object(fields) = fields else {
            panic!("not an object: {fields}");
        };
        message.as_object_mut().unwrap().extend(fields);
        (
            serde_json::from_value(message).unwrap(),
            serde_json::from_value(session).unwrap(),
        )
    }

    #[test]
    fn a_failed_turn_is_an_error_with_its_reason() {
        let (message, _) = ended(json!({}));
        assert!(Ended::of(&message, None).check().is_ok());
        let mut result = json!({
            "text": "", "error": "boom", "truncated": false, "stop_reason": "provider_error",
            "usage": {}, "wall_ms": 1,
        });
        for (state, reason, error, why) in [
            ("failed", json!("provider_error"), json!("boom"), "boom"),
            ("cancelled", json!("by_ocean"), json!(null), "by_ocean"),
            ("interrupted", json!(null), json!(null), "interrupted"),
        ] {
            result["error"] = error;
            let (message, _) = ended(json!({"state": state, "reason": reason, "result": result}));
            let ended = Ended::of(&message, None);
            let error = ended.check().unwrap_err().to_string();
            assert_eq!(error, format!("daemon reported error: {why}"));
            assert!(usage_footer(&ended).contains("ok=false wall=1ms code=1"));
        }
    }

    #[test]
    fn the_text_of_a_cut_result_comes_from_the_session() {
        let whole = "The whole\nanswer\n";
        let steps = "→ read({\"path\":\"a\"})\n← read ok\n← bash error\n";
        let cut = json!({
            "text": "swer\n", "error": null, "truncated": true, "stop_reason": "completed",
            "usage": {}, "wall_ms": 1,
        });
        for (result, kept, read) in [(cut, "swer\n", whole), (json!(null), "", whole)] {
            let (message, session) = ended(json!({"result": result}));
            assert!(message.is_cut());
            assert_eq!(Ended::of(&message, None).text, kept);
            let ended = Ended::of(&message, Some(&session));
            assert_eq!((ended.text.as_str(), ended.steps.as_str()), (read, steps));
        }
        let (message, session) = ended(json!({}));
        assert_eq!(Ended::of(&message, Some(&session)).text, "out\n");
    }

    #[test]
    fn usage_footer_includes_token_fields() {
        let (message, _) = ended(json!({}));
        let footer = usage_footer(&Ended::of(&message, None));
        assert!(footer.contains("ok=true"));
        assert!(footer.contains("wall=1234ms code=0 stop_reason=completed"));
        assert!(footer.contains("in=10"));
        assert!(footer.contains("out=20"));
        assert!(footer.contains("cache_read=5"));
        assert!(footer.contains("cache_write=3"));
        assert!(footer.contains("total=38"));
    }

    // --- permission policy core (OCEAN-212) --------------------------------
    //
    // `resolve_permission` is the testable heart of the approval path: it must
    // NEVER silent-allow a gated tool call in a non-interactive context. These
    // assertions pin that contract.

    #[test]
    fn non_interactive_no_flag_denies() {
        // Default mode (Prompt) without a TTY must DENY, never silent-allow.
        let d = resolve_permission(PermissionMode::Prompt, false, false)
            .expect("non-interactive prompt mode must resolve to a decision, not ask");
        assert!(matches!(d, PermissionDecision::Deny { .. }));
    }

    #[test]
    fn interactive_prompt_defers_to_operator() {
        // Prompt + TTY returns None: caller must ask the operator via stdin.
        assert!(resolve_permission(PermissionMode::Prompt, true, false).is_none());
    }

    #[test]
    fn allow_mode_allows_session_regardless_of_tty() {
        for tty in [true, false] {
            let d = resolve_permission(PermissionMode::Allow, tty, false)
                .expect("allow mode resolves without asking");
            assert!(matches!(d, PermissionDecision::AllowSession));
        }
    }

    #[test]
    fn no_mode_allows_a_call_that_needs_a_person() {
        for mode in [PermissionMode::Prompt, PermissionMode::Allow] {
            assert_eq!(resolve_permission(mode, true, true), None, "{mode:?} asks");
            assert!(matches!(
                resolve_permission(mode, false, true),
                Some(PermissionDecision::Deny { reason: Some(why) }) if why.contains("person")
            ));
        }
    }

    #[test]
    fn the_operator_sees_the_whole_call_and_allows_it_once() {
        let args = serde_json::json!({
            "number": 7,
            "reason": "all\ngreen\u{1b}[2J",
            "zeal": "x".repeat(5_000),
        });
        let question = operator_question("land_pr", "why", &args, true);
        for line in [
            "\n[ocean-rs] tool 'land_pr' wants to run: why\n",
            "  number: 7\n",
            &format!("  zeal: {}\n", "x".repeat(5_000)),
            "  The agent says: all\n",
            "    green\\u{1b}[2J\n",
            "  lines above: 4. [a]llow once / [d]eny ",
        ] {
            assert!(question.contains(line), "{line:?} in {question:?}");
        }
        assert!(!question.contains('\u{1b}'));
        assert!(operator_question("write", "why", &args, false).contains("allow [s]ession"));

        assert_eq!(operator_answer(" A\n", true), PermissionDecision::Allow);
        for line in ["s\n", "session\n", "\n", "", "sure\n"] {
            assert!(matches!(
                operator_answer(line, true),
                PermissionDecision::Deny { .. }
            ));
        }
        assert_eq!(
            operator_answer("s\n", false),
            PermissionDecision::AllowSession
        );
    }

    #[test]
    fn deny_mode_denies_regardless_of_tty() {
        for tty in [true, false] {
            for person_required in [true, false] {
                let d = resolve_permission(PermissionMode::Deny, tty, person_required)
                    .expect("deny mode resolves without asking");
                assert!(matches!(d, PermissionDecision::Deny { .. }));
            }
        }
    }

    #[test]
    fn env_parses_known_values_and_rejects_garbage() {
        std::env::set_var("OCEAN_CLI_PERMISSION", "allow");
        assert_eq!(permission_mode_from_env(), Some(PermissionMode::Allow));
        std::env::set_var("OCEAN_CLI_PERMISSION", "DENY");
        assert_eq!(permission_mode_from_env(), Some(PermissionMode::Deny));
        std::env::set_var("OCEAN_CLI_PERMISSION", "prompt");
        assert_eq!(permission_mode_from_env(), Some(PermissionMode::Prompt));
        std::env::set_var("OCEAN_CLI_PERMISSION", "bananas");
        assert_eq!(permission_mode_from_env(), None);
        std::env::remove_var("OCEAN_CLI_PERMISSION");
        assert_eq!(permission_mode_from_env(), None);
    }
}
