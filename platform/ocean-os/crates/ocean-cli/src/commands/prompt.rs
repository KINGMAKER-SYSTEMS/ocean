//! `ocean prompt`: one turn, with its permission questions answered here.

use std::{
    collections::VecDeque,
    io::{IsTerminal, Write},
};

use anyhow::Context;
use clap::ValueEnum;
use ocean_core::{
    permission_answer, permission_details, EventEnvelope, OceanEvent, PermissionControlResponse,
    PermissionDecision, PermissionDecisionRequest, PermissionDetail, PromptRequest, PromptResponse,
};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::{resolve_cwd, Daemon};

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
    let Daemon { client, base, .. } = daemon;
    let prompt = prompt.join(" ");
    anyhow::ensure!(!prompt.trim().is_empty(), "prompt required");

    // CLI mints the turn's request_id so the permission bridge knows
    // exactly which `PermissionRequest`s on the global control feed are
    // ours — no need to wait for a `TurnStarted` to learn it.
    let request_id = uuid::Uuid::new_v4();
    // OCEAN-185 (P0): mint the per-turn permission secret. It rides the
    // turn body and is replayed on every decision POST; the daemon binds
    // the gate to it and never broadcasts it on /v1/events, so a localhost
    // page that sniffs the permission_id can't approve our gated tools.
    let decision_token = ocean_core::mint_decision_token();
    let mode = permission_mode
        .or(yolo.then_some(PermissionMode::Allow))
        .or_else(permission_mode_from_env)
        .unwrap_or_default();
    // A question goes to stderr and its answer comes from stdin. Unless
    // both are a terminal (piped/CI) nobody can see and answer it, so it
    // falls back to the policy default (DENY unless --yolo or an allow
    // mode was given).
    let is_tty = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();

    // Subscribe to the control event stream BEFORE submitting the turn so
    // a gated tool call's PermissionRequest is never missed while
    // /v1/prompt blocks. `--yolo` needs it too: the daemon still asks
    // about a call that needs a person.
    let bridge = match client
        .get(format!("{base}/v1/events"))
        .header("Accept", "text/event-stream")
        .send()
        .await
        .and_then(|r| r.error_for_status())
    {
        Ok(response) => Some(tokio::spawn(permission_bridge(
            client.clone(),
            (*base).to_owned(),
            decision_token.clone(),
            mode,
            is_tty,
            TurnEvents {
                response,
                buffer: Vec::new(),
                request_id,
            },
        ))),
        Err(err) => {
            eprintln!(
                "[ocean-rs] warning: could not subscribe to permission events ({err}); gated tool calls may hang"
            );
            None
        }
    };

    let req = PromptRequest {
        request_id: Some(request_id),
        prompt,
        images: None,
        session_id: None,
        create_if_missing: true,
        max_turns,
        yolo,
        cwd: resolve_cwd(daemon.project),
        project_id: None,
        client_type: Some("cli".into()),
        // OCEAN-185: bind this turn's permission gate to us. Sent even
        // under yolo (harmless — no gate fires); required when gated.
        decision_token: Some(decision_token.clone()),
    };
    let res: anyhow::Result<PromptResponse> = async {
        let response = client
            .post(format!("{base}/v1/prompt"))
            .json(&req)
            .send()
            .await?;
        let status = response.status();
        response
            .json()
            .await
            .with_context(|| format!("invalid prompt response (HTTP {status})"))
    }
    .await;

    // The turn returned (or failed): tear the bridge down regardless.
    if let Some(handle) = bridge {
        handle.abort();
    }
    let res = res?;

    if !res.stderr.trim().is_empty() {
        eprintln!("{}", res.stderr.trim_end());
    }
    print!("{}", res.stdout);
    eprintln!("{}", usage_footer(&res));
    // Print output above before failing so it isn't lost when ok:false.
    check_response(&res)?;
    Ok(())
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
fn usage_footer(res: &PromptResponse) -> String {
    let u = &res.usage;
    format!(
        "\n[ocean-rs: ok={} wall={}ms code={} stop_reason={} rss=daemon tokens: in={} out={} cache_read={} cache_write={} total={}]",
        res.ok, res.wall_ms, res.code.unwrap_or(if res.ok { 0 } else { 1 }), res.stop_reason, u.input, u.output, u.cache_read, u.cache_write, u.total_tokens
    )
}

/// Decide the process exit semantics for a prompt response: a daemon that
/// returns HTTP 200 with `ok:false` is still a failed turn, so surface it as an
/// error (the caller prints stdout first so output isn't lost).
fn check_response(res: &PromptResponse) -> anyhow::Result<()> {
    anyhow::ensure!(res.ok, "daemon reported error: {}", res.stderr.trim());
    Ok(())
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
    permission_id: uuid::Uuid,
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

/// The daemon's `/v1/events` SSE feed, cut down to one turn.
struct TurnEvents {
    response: reqwest::Response,
    buffer: Vec<u8>,
    request_id: uuid::Uuid,
}

impl TurnEvents {
    /// The next event of the turn, or `None` once the feed is closed. A dropped
    /// call loses nothing.
    async fn next(&mut self) -> Option<EventEnvelope> {
        loop {
            // SSE frames are newline-delimited `field: value` lines, and each
            // `data:` payload is a whole EventEnvelope. Other frames are skipped.
            while let Some(end) = self.buffer.iter().position(|&byte| byte == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=end).collect();
                let envelope = String::from_utf8_lossy(&line)
                    .strip_prefix("data:")
                    .and_then(|data| serde_json::from_str::<EventEnvelope>(data.trim()).ok())
                    .filter(|envelope| envelope.request_id == Some(self.request_id));
                if envelope.is_some() {
                    return envelope;
                }
            }
            match self.response.chunk().await {
                Ok(Some(chunk)) => self.buffer.extend_from_slice(&chunk),
                Ok(None) => return None,
                Err(err) => {
                    eprintln!("[ocean-rs] permission event stream error: {err}");
                    return None;
                }
            }
        }
    }
}

/// Resolve each `PermissionRequest` of our turn (TTY prompt or policy default)
/// and POST the decision so the blocked turn unblocks. While a question waits
/// for its answer the feed is still read: a call that the daemon settles by
/// itself takes its question back and makes way for the next one.
///
/// Mirrors the ACP permission bridge (OCEAN-146): subscribe BEFORE the turn is
/// submitted so a gated tool call's `PermissionRequest` is never missed even
/// though `/v1/prompt` stays blocked the whole time. Because the CLI mints its
/// own `request_id` and sets it on the request, we already know what to match —
/// no need to wait for a `TurnStarted` to learn it.
///
/// Runs until the daemon emits a terminal event (`TurnFinished` / `Cancelled` /
/// `Error`) for our turn or the feed closes and every question is answered; the
/// caller also aborts it once the HTTP turn returns.
async fn permission_bridge(
    client: reqwest::Client,
    base_url: String,
    // OCEAN-185: the per-turn secret this CLI minted and sent on the turn. Each
    // decision POST must replay it or the daemon rejects it 403.
    decision_token: String,
    mode: PermissionMode,
    is_tty: bool,
    mut events: TurnEvents,
) {
    let decide = async |permission_id, decision, by_person| {
        let body = PermissionDecisionRequest {
            permission_id,
            decision,
            decision_token: Some(decision_token.clone()),
            by_person,
        };
        if let Err(err) = post_decision(&client, &base_url, &body).await {
            eprintln!("[ocean-rs] failed to POST permission decision: {err}");
        }
    };
    let mut operator = Operator::default();
    // The first question is the one on screen.
    let mut questions: VecDeque<Question> = VecDeque::new();
    let mut connected = true;
    while connected || !questions.is_empty() {
        let person_required = questions.front().is_some_and(|q| q.person_required);
        let envelope = tokio::select! {
            biased;
            envelope = events.next(), if connected => envelope,
            decision = operator.answer(person_required), if !questions.is_empty() => {
                if let Some(question) = questions.pop_front() {
                    decide(question.permission_id, decision, true).await;
                }
                if let Some(next) = questions.front() {
                    operator.ask(next);
                }
                continue;
            }
        };
        let Some(envelope) = envelope else {
            connected = false;
            continue;
        };
        match (envelope.event, envelope.permission_id) {
            (
                OceanEvent::PermissionRequest {
                    tool,
                    reason,
                    args,
                    person_required,
                    ..
                },
                Some(permission_id),
            ) => match resolve_permission(mode, is_tty, person_required) {
                Some(decision) => {
                    if let PermissionDecision::Deny { reason: Some(why) } = &decision {
                        eprintln!("[ocean-rs] tool '{tool}' denied: {why}");
                    }
                    decide(permission_id, decision, false).await;
                }
                None => {
                    questions.push_back(Question {
                        permission_id,
                        text: operator_question(&tool, &reason, &args, person_required),
                        tool,
                        person_required,
                    });
                    if questions.len() == 1 {
                        operator.ask(&questions[0]);
                    }
                }
            },
            // Our own answers come back here too; their questions are gone.
            (
                OceanEvent::PermissionDecision {
                    allowed,
                    reason,
                    device,
                },
                Some(permission_id),
            ) => {
                let settled = questions
                    .iter()
                    .position(|question| question.permission_id == permission_id);
                let Some(index) = settled else { continue };
                if let Some(question) = questions.remove(index) {
                    let from_device = device
                        .as_deref()
                        .map(|name| permission_answer(allowed, reason.as_deref(), Some(name)));
                    eprintln!(
                        "\n[ocean-rs] tool '{}' no longer waits for an answer: {}",
                        question.tool,
                        from_device
                            .or(reason)
                            .unwrap_or_else(|| "it was answered somewhere else".into())
                    );
                }
                if let Some(next) = questions.front().filter(|_| index == 0) {
                    operator.ask(next);
                }
            }
            (
                OceanEvent::TurnFinished { .. }
                | OceanEvent::Cancelled { .. }
                | OceanEvent::Error { .. },
                _,
            ) => return,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_core::TokenUsage;

    fn response(ok: bool) -> PromptResponse {
        PromptResponse {
            ok,
            request_id: None,
            session_id: None,
            code: Some(if ok { 0 } else { 1 }),
            stop_reason: "unknown".into(),
            model_rounds: 0,
            wall_ms: 1234,
            stdout: "out".into(),
            terminal_error: None,
            stderr: "boom".into(),
            cwd: String::new(),
            tool_activity: String::new(),
            usage: TokenUsage {
                input: 10,
                output: 20,
                cache_read: 5,
                cache_write: 3,
                total_tokens: 38,
                context_tokens: 12,
                context_window: 200_000,
                context_is_floor: false,
            },
        }
    }

    #[test]
    fn check_response_errors_on_ok_false() {
        let res = response(false);
        let err = check_response(&res).expect_err("ok:false must be an error");
        assert!(err.to_string().contains("daemon reported error"));
        assert!(err.to_string().contains("boom"));
    }

    #[test]
    fn check_response_ok_on_ok_true() {
        let res = response(true);
        assert!(check_response(&res).is_ok());
    }

    #[test]
    fn usage_footer_includes_token_fields() {
        let footer = usage_footer(&response(true));
        assert!(footer.contains("ok=true"));
        assert!(footer.contains("wall=1234ms"));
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

    #[test]
    fn permission_request_envelope_scoped_to_our_turn_decodes() {
        // Integration-shaped check: a real PermissionRequest envelope (the exact
        // shape the bridge filters on) must decode, carry our request_id, and a
        // scripted "allow" decision must produce the AllowSession wire body that
        // unblocks the daemon waiter.
        let request_id = uuid::Uuid::new_v4();
        let permission_id = uuid::Uuid::new_v4();
        let raw = serde_json::json!({
            "id": uuid::Uuid::new_v4(),
            "at": "2026-06-07T00:00:00Z",
            "request_id": request_id,
            "permission_id": permission_id,
            "type": "permission_request",
            "tool": "write_file",
            "reason": "modify /etc/hosts",
            "args": {"path": "/etc/hosts"}
        });
        let env: EventEnvelope = serde_json::from_value(raw).expect("decode envelope");
        assert_eq!(env.request_id, Some(request_id));
        assert_eq!(env.permission_id, Some(permission_id));
        assert!(matches!(env.event, OceanEvent::PermissionRequest { .. }));

        // Scripted allow (operator chose allow-session) → wire body the daemon
        // decision endpoint expects.
        let decision = resolve_permission(PermissionMode::Allow, true, false)
            .expect("allow resolves without asking");
        let token = ocean_core::mint_decision_token();
        let body = PermissionDecisionRequest {
            permission_id,
            decision,
            decision_token: Some(token.clone()),
            by_person: false,
        };
        let wire = serde_json::to_value(&body).unwrap();
        assert_eq!(wire["decision"], "allow_session");
        assert_eq!(wire["permission_id"], permission_id.to_string());
        // OCEAN-185: the decision body carries the per-turn secret on the wire.
        assert_eq!(wire["decision_token"], token);
    }
}
