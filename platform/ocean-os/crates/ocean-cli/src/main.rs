use anyhow::Context;
use clap::{Parser, Subcommand, ValueEnum};
use ocean_core::{
    permission_answer, permission_details, EventEnvelope, HealthResponse, OceanEvent,
    PermissionControlResponse, PermissionDecision, PermissionDecisionRequest, PermissionDetail,
    PromptRequest, PromptResponse, SessionId, SessionResponse,
};
use serde_json::Value;
use std::{
    collections::VecDeque,
    io::{IsTerminal, Write},
};
use tokio::sync::oneshot;

mod extension;
mod extension_author;

use extension::ExtensionCmd;

/// How the CLI answers a daemon `PermissionRequest`. No mode allows a call that
/// needs a person who saw its details.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
#[value(rename_all = "lower")]
enum PermissionMode {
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

fn resolve_cwd(project: Option<&str>) -> String {
    // OCEAN_PROJECT env var takes lowest precedence among explicit overrides
    if let Some(path) = project.filter(|p| !p.is_empty()) {
        return path.to_string();
    }
    if let Ok(path) = std::env::var("OCEAN_PROJECT") {
        if !path.is_empty() {
            return path;
        }
    }
    std::env::current_dir()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// Sub-commands of `ocean agents`.
#[derive(Debug, Subcommand)]
enum AgentsCmd {
    /// Lint one or all agent folders under the agents root. Exits non-zero
    /// when any error-severity diagnostic is found.
    ///
    /// Checks performed:
    ///   error  — agent.toml does not parse or has an unknown key
    ///   error  — instructions.md missing or empty (no system prompt)
    ///   error  — model alias not in known Ocean models catalogue
    ///   warn   — tool name not a known builtin, or outside `capabilities`
    ///   warn   — `yolo = true`, which gives nothing
    ///   warn   — subagent folder listed but fails to resolve
    ///   warn   — skill file exists but is blank
    ///
    /// The agents root is $OCEAN_AGENTS_DIR, else `./agents`.
    Lint {
        /// Lint a single agent folder at this path instead of scanning the
        /// entire agents root. The folder name becomes the agent name.
        #[arg(value_name = "PATH")]
        path: Option<std::path::PathBuf>,
    },
}

#[derive(Debug, Parser)]
#[command(name = "ocean-rs", about = "Ocean OS agent runtime client")]
struct Cli {
    #[arg(
        long,
        env = "OCEAN_DAEMON_URL",
        default_value = "http://127.0.0.1:4780"
    )]
    url: String,
    /// Working directory / project root for the session.
    /// Overrides OCEAN_PROJECT env var and current directory.
    #[arg(long, env = "OCEAN_PROJECT")]
    project: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    Health,
    Prompt {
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
    },
    Sessions,
    Session {
        id: SessionId,
    },
    /// Author subprocess tool plugins or inspect daemon-owned extension state.
    Extension {
        #[command(subcommand)]
        subcmd: ExtensionCmd,
    },
    /// Onboard onto Ocean: verify a bedrock API token and print what to set.
    /// The interactive initiation surface — run it with no flags and it walks
    /// you through entering the URL + token; or pass `--bedrock-url`/`--token`
    /// (or set OCEAN_BEDROCK_URL / OCEAN_BEDROCK_TOKEN). Hits
    /// `<bedrock-url>/api/v1/info`, and on success prints the resolved principal
    /// plus the two env exports to add to your shell.
    Onboard {
        /// ocean-bedrock base URL (e.g. http://localhost:8080). Prompted if absent.
        #[arg(long, env = "OCEAN_BEDROCK_URL")]
        bedrock_url: Option<String>,
        /// The bedrock API token (admin issues via `npm run token:create`).
        /// Prompted if absent.
        #[arg(long, env = "OCEAN_BEDROCK_TOKEN")]
        token: Option<String>,
    },
    /// Agent folder (folder-as-agent) management.
    Agents {
        #[command(subcommand)]
        subcmd: AgentsCmd,
    },
    #[command(flatten)]
    Shared(ocean_cli::Command),
}

/// Resolve an onboarding value: use the supplied one (trimmed), else prompt for
/// it interactively on a TTY. A piped/CI invocation with no value errors rather
/// than hanging on stdin — onboarding is interactive-or-explicit, never silent.
fn resolve_or_prompt(provided: Option<String>, label: &str) -> anyhow::Result<String> {
    if let Some(v) = provided {
        let v = v.trim().to_string();
        if !v.is_empty() {
            return Ok(v);
        }
    }
    anyhow::ensure!(
        std::io::stdin().is_terminal(),
        "{label} required — pass the flag or set the env var (no TTY to prompt)"
    );
    eprint!("[ocean onboard] enter {label}: ");
    std::io::stderr().flush().ok();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let v = line.trim().to_string();
    anyhow::ensure!(!v.is_empty(), "{label} cannot be empty");
    Ok(v)
}

/// Build the onboarding log record (the client-side "log trip"): when, which
/// box, and the resolved principal. Pure so it's unit-testable; `ts_ms` is the
/// caller's clock.
fn onboarding_record(
    bedrock_url: &str,
    info: &serde_json::Value,
    ts_ms: u128,
) -> serde_json::Value {
    serde_json::json!({
        "ts_ms": ts_ms,
        "event": "onboard",
        "bedrock_url": bedrock_url.trim_end_matches('/'),
        "instance": info["instance"].as_str(),
        "principal": info["principal"].clone(),
    })
}

/// Where the local onboarding log lives: `$OCEAN_ONBOARD_LOG`, else
/// `$HOME/.local/state/ocean/onboarding.jsonl` (XDG state convention). `None`
/// when no home is resolvable and no override is set.
fn onboarding_log_path() -> Option<std::path::PathBuf> {
    if let Ok(p) = std::env::var("OCEAN_ONBOARD_LOG") {
        return Some(std::path::PathBuf::from(p));
    }
    let home = std::env::var("HOME").ok().filter(|h| !h.is_empty())?;
    Some(std::path::Path::new(&home).join(".local/state/ocean/onboarding.jsonl"))
}

/// Append the onboarding record as one JSONL line. Fail-soft — a logging error
/// is warned to stderr and never propagated, so it can't fail a good onboard.
fn record_onboarding(bedrock_url: &str, info: &serde_json::Value) {
    let Some(path) = onboarding_log_path() else {
        return;
    };
    let ts_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let line = onboarding_record(bedrock_url, info, ts_ms).to_string();
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        writeln!(f, "{line}")
    };
    if let Err(e) = write() {
        eprintln!(
            "[ocean-rs] onboarding logged-trip write failed ({}): {e}",
            path.display()
        );
    }
}

/// Render the onboarding success summary from a bedrock `/api/v1/info` body:
/// the resolved principal + the two env exports a coworker should persist.
/// Pure (no I/O) so it's unit-testable.
fn format_onboard_summary(base_url: &str, token: &str, info: &serde_json::Value) -> String {
    let p = &info["principal"];
    let name = p["name"].as_str().unwrap_or("?");
    let role = p["role"].as_str().unwrap_or("?");
    let scopes = p["scopes"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let instance = info["instance"].as_str().unwrap_or("ocean-bedrock");
    format!(
        "ok connected to {instance} (api {})\n  principal: {name} (role={role}, scopes=[{scopes}])\n\nAdd these to your shell profile to persist:\n  export OCEAN_BEDROCK_URL=\"{}\"\n  export OCEAN_BEDROCK_TOKEN=\"{}\"",
        info["apiVersion"].as_str().unwrap_or("v1"),
        base_url.trim_end_matches('/'),
        token,
    )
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

fn urlencoding(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        let safe = byte.is_ascii_alphanumeric()
            || byte == b'-'
            || byte == b'_'
            || byte == b'.'
            || byte == b'~';
        if safe {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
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

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let base = cli.url.trim_end_matches('/');
    let client = reqwest::Client::new();
    match cli.cmd {
        Cmd::Shared(command) => ocean_cli::run(command)?,
        Cmd::Health => {
            let res: HealthResponse = client
                .get(format!("{base}/health"))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            println!(
                "{} {} backend={}",
                if res.ok { "ok" } else { "error" },
                res.service,
                res.backend
            );
        }
        Cmd::Prompt {
            prompt,
            yolo,
            permission_mode,
            max_turns,
        } => {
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
                    base.to_owned(),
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
                cwd: resolve_cwd(cli.project.as_deref()),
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
        }
        Cmd::Sessions => {
            let cwd = resolve_cwd(cli.project.as_deref());
            let url = format!("{}/v1/sessions?cwd={}", base, urlencoding(&cwd));
            let text = client
                .get(url)
                .send()
                .await?
                .error_for_status()?
                .text()
                .await
                .context("read sessions response")?;
            println!("{text}");
        }
        Cmd::Session { id } => {
            let response = client
                .get(format!("{base}/v1/sessions/{id}"))
                .send()
                .await?;
            let status = response.status();
            let body: SessionResponse = response.json().await.context("read session response")?;
            anyhow::ensure!(
                status.is_success() && body.ok,
                "{}",
                body.error
                    .unwrap_or_else(|| format!("session request failed: {status}"))
            );
            println!("{}", serde_json::to_string_pretty(&body)?);
        }
        Cmd::Extension { subcmd } => extension::run(&client, base, subcmd).await?,
        Cmd::Onboard { bedrock_url, token } => {
            let bedrock_url = resolve_or_prompt(
                bedrock_url,
                "ocean-bedrock URL (e.g. http://localhost:8080)",
            )?;
            let token = resolve_or_prompt(token, "bedrock API token")?;
            let url = format!("{}/api/v1/info", bedrock_url.trim_end_matches('/'));
            let resp = client
                .get(&url)
                .header("Authorization", format!("Bearer {token}"))
                .send()
                .await
                .with_context(|| format!("GET {url} (is ocean-bedrock running / URL right?)"))?;
            let status = resp.status();
            let body: serde_json::Value =
                resp.json().await.context("read bedrock /info response")?;
            anyhow::ensure!(
                status.is_success() && body["ok"] != serde_json::Value::Bool(false),
                "bedrock rejected the token ({status}): {}",
                body["error"].as_str().unwrap_or("unknown error")
            );
            println!("{}", format_onboard_summary(&bedrock_url, &token, &body));
            // Leave a local "log trip": record the successful onboarding (which
            // box, which principal, when) so a coworker has a trail of what they
            // connected to — the client-side complement to bedrock's token-issue
            // audit. Fail-soft: a logging failure never fails the onboard.
            record_onboarding(&bedrock_url, &body);
        }
        Cmd::Agents { subcmd } => {
            agents_lint_cmd(subcmd)?;
        }
    }
    Ok(())
}

/// Where folder-as-agent definitions live: `$OCEAN_AGENTS_DIR`, else `./agents`.
fn agents_root() -> std::path::PathBuf {
    std::env::var("OCEAN_AGENTS_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("agents"))
}

/// One printed `ocean agents lint` line per diagnostic.
fn lint_lines(name: &str, diags: &[ocean_agent::agentdir::Diagnostic]) -> Vec<String> {
    diags
        .iter()
        .map(|d| {
            let loc = d
                .path
                .as_ref()
                .map(|p| format!(" ({})", p.display()))
                .unwrap_or_default();
            format!("{name}: {}{loc}: {}", d.severity, d.message)
        })
        .collect()
}

/// Handler for `ocean agents lint [path]` — synchronous, no daemon required.
fn agents_lint_cmd(subcmd: AgentsCmd) -> anyhow::Result<()> {
    use ocean_agent::agentdir::{discover, resolve, validate, Severity};

    let AgentsCmd::Lint { path } = subcmd;

    // Collect (root, agent_name) pairs to lint.
    let targets: Vec<(std::path::PathBuf, String)> = match path {
        Some(p) => {
            // Single-path mode: parent dir is the "agents root", folder name is
            // the agent name — matches how resolve() interprets the on-disk tree.
            let p = p
                .canonicalize()
                .with_context(|| format!("path does not exist: {}", p.display()))?;
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_string())
                .with_context(|| {
                    format!("cannot determine agent name from path: {}", p.display())
                })?;
            let parent = p
                .parent()
                .unwrap_or(std::path::Path::new("."))
                .to_path_buf();
            vec![(parent, name)]
        }
        None => {
            let root = agents_root();
            let names = discover(&root);
            names.into_iter().map(|name| (root.clone(), name)).collect()
        }
    };

    if targets.is_empty() {
        eprintln!("[ocean agents lint] no agent folders found");
        return Ok(());
    }

    let mut any_error = false;
    for (root, name) in &targets {
        let def = match resolve(root, name) {
            Ok(d) => d,
            Err(e) => {
                println!("error: {name}: {e}");
                any_error = true;
                continue;
            }
        };
        let diags = validate(&def);
        if diags.is_empty() {
            println!("{name}: ok");
        } else {
            for line in lint_lines(name, &diags) {
                println!("{line}");
            }
            if diags.iter().any(|d| d.severity == Severity::Error) {
                any_error = true;
            }
        }
    }

    if any_error {
        std::process::exit(1);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_core::TokenUsage;

    #[test]
    fn onboarding_record_captures_box_and_principal() {
        let info = serde_json::json!({
            "instance": "ocean-bedrock",
            "principal": { "name": "alice", "role": "agent", "scopes": ["/docs"] }
        });
        let rec = onboarding_record("http://localhost:8080/", &info, 1_700_000_000_000);
        assert_eq!(rec["event"], "onboard");
        assert_eq!(rec["ts_ms"], 1_700_000_000_000u64);
        // URL is trimmed of the trailing slash.
        assert_eq!(rec["bedrock_url"], "http://localhost:8080");
        assert_eq!(rec["instance"], "ocean-bedrock");
        assert_eq!(rec["principal"]["name"], "alice");
        assert_eq!(rec["principal"]["role"], "agent");
    }

    #[test]
    fn agents_lint_reports_unknown_tool_as_warning() {
        use ocean_agent::agentdir::{resolve, validate};
        let root = std::env::temp_dir().join(format!("ocean-cli-lint-{}", std::process::id()));
        std::fs::create_dir_all(root.join("bot")).unwrap();
        std::fs::write(root.join("bot/agent.toml"), "tools = ['raed']\n").unwrap();
        std::fs::write(root.join("bot/instructions.md"), "Do stuff.\n").unwrap();

        let lines = lint_lines("bot", &validate(&resolve(&root, "bot").unwrap()));
        std::fs::remove_dir_all(&root).unwrap();
        assert!(
            lines.iter().any(|line| line.starts_with("bot: warn")
                && line.contains("\"raed\"")
                && line.contains("turn is refused")),
            "{lines:?}"
        );
    }

    #[test]
    fn resolve_or_prompt_uses_provided_value_trimmed() {
        // A supplied value is used verbatim (trimmed) without touching stdin.
        assert_eq!(
            resolve_or_prompt(Some("  http://localhost:8080  ".into()), "url").unwrap(),
            "http://localhost:8080"
        );
    }

    #[test]
    fn urlencoding_keeps_unreserved_and_percent_encodes_the_rest() {
        // The RFC 3986 unreserved set (alnum plus -_.~) passes through.
        assert_eq!(urlencoding("AZaz09-_.~"), "AZaz09-_.~");
        // Path separators and spaces are encoded in cwd queries and paths.
        assert_eq!(urlencoding("/Users/me/my dir"), "%2FUsers%2Fme%2Fmy%20dir");
        // Reserved characters must not leak into the query string.
        assert_eq!(urlencoding("a&b=c?d#e"), "a%26b%3Dc%3Fd%23e");
        // Multi-byte UTF-8 encodes every byte with uppercase hex.
        assert_eq!(urlencoding("é"), "%C3%A9");
        // Empty input stays empty.
        assert_eq!(urlencoding(""), "");
    }

    #[test]
    fn onboard_summary_reports_principal_and_exports() {
        let info = serde_json::json!({
            "instance": "ocean-bedrock",
            "apiVersion": "v1",
            "principal": { "name": "alice", "role": "agent", "scopes": ["/docs", "/context"] }
        });
        let out = format_onboard_summary("http://localhost:8080/", "tok_abc", &info);
        assert!(out.contains("ocean-bedrock"), "names the instance: {out}");
        assert!(out.contains("alice"), "names the principal: {out}");
        assert!(out.contains("role=agent"), "shows the role: {out}");
        assert!(out.contains("/docs, /context"), "lists scopes: {out}");
        // base url is trimmed of the trailing slash in the export line
        assert!(
            out.contains("export OCEAN_BEDROCK_URL=\"http://localhost:8080\""),
            "emits the url export: {out}"
        );
        assert!(
            out.contains("export OCEAN_BEDROCK_TOKEN=\"tok_abc\""),
            "emits the token export: {out}"
        );
    }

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
    fn extension_read_commands_parse_without_local_state_access() {
        let project_id = uuid::Uuid::new_v4();
        let inspect = Cli::try_parse_from([
            "ocean-rs",
            "extension",
            "inspect",
            "example.phase-one",
            "--project-id",
            &project_id.to_string(),
        ])
        .expect("inspect command parses");
        assert!(matches!(
            inspect.cmd,
            Cmd::Extension {
                subcmd: ExtensionCmd::Inspect { id, project_id: Some(parsed) }
            } if id == "example.phase-one" && parsed == project_id
        ));

        let doctor = Cli::try_parse_from(["ocean-rs", "extension", "doctor", "example.phase-one"])
            .expect("doctor command parses");
        assert!(matches!(
            doctor.cmd,
            Cmd::Extension {
                subcmd: ExtensionCmd::Doctor { id, project_id: None }
            } if id == "example.phase-one"
        ));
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
