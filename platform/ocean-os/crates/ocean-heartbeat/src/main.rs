use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Scheduleable Ocean routines: prompt-injection hooks now, courier jobs later.
#[derive(Debug, Parser)]
#[command(name = "ocean-heartbeat")]
#[command(about = "Run or generate schedulers for Ocean daemon routines")]
struct Cli {
    /// Local daemon URL.
    #[arg(
        long,
        env = "OCEAN_DAEMON_URL",
        default_value = "http://127.0.0.1:4780"
    )]
    daemon_url: String,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run one configured heartbeat now.
    Run {
        /// TOML routine file.
        #[arg(long)]
        config: PathBuf,
    },
    /// Write a starter TOML routine file.
    Init {
        /// Destination TOML file.
        #[arg(long)]
        config: PathBuf,
        /// Workspace/repo cwd sent to the daemon.
        #[arg(long)]
        cwd: PathBuf,
        /// Routine id.
        #[arg(long, default_value = "ocean-site-docs")]
        id: String,
    },
    /// Print a render-protocol component snapshot for PWA/dashboard clients.
    Component {
        /// TOML routine file to render.
        #[arg(long)]
        config: PathBuf,
        /// Optional session id to include when wrapping as an AgentTurnEvent.
        #[arg(long)]
        session_id: Option<String>,
        /// Emit only {kind, props, ...} instead of an AgentTurnEvent-like envelope.
        #[arg(long)]
        props_only: bool,
    },
    /// Print a macOS launchd plist for this routine. Does not install it.
    Launchd {
        /// TOML routine file the launchd job should run.
        #[arg(long)]
        config: PathBuf,
        /// launchd label.
        #[arg(long)]
        label: Option<String>,
        /// Start interval in seconds.
        #[arg(long)]
        every_seconds: Option<u64>,
        /// Path to the ocean-heartbeat binary launchd should execute.
        #[arg(long)]
        bin: Option<PathBuf>,
    },
    /// One-shot event-triggered wake: post a single turn to an Ocean session
    /// and (by default) wait for it to finish.
    ///
    /// This is the generic push-wake primitive for external channels — pad
    /// watchers (stitchpad), cron shims, notification bridges — anything that
    /// needs "nudge that agent now" without linking against Ocean or knowing
    /// daemon internals. Exit contract (adapter-friendly):
    ///   0 = turn delivered and completed
    ///   3 = deferred (daemon at capacity, or wait timed out) — retry later
    ///   1 = failed (daemon unreachable, unknown session, turn failed)
    Wake {
        /// Session to wake. Wins over --session-file.
        #[arg(long)]
        session_id: Option<String>,
        /// Durable session-id file (read when --session-id is absent; updated
        /// after a successful post).
        #[arg(long)]
        session_file: Option<PathBuf>,
        /// Prompt text for the wake turn. Use `-` to read stdin.
        #[arg(long)]
        prompt: String,
        /// Working directory for the turn.
        #[arg(long)]
        cwd: PathBuf,
        /// Client type reported to the daemon.
        #[arg(long, default_value = "wake")]
        client_type: String,
        /// Optional project id for daemon project routing.
        #[arg(long)]
        project_id: Option<String>,
        /// Seconds to wait for the turn to finish before deferring (exit 3).
        #[arg(long, default_value_t = 600)]
        timeout_seconds: u64,
        /// Ack-only: don't wait for TurnFinished on the event stream.
        #[arg(long)]
        no_wait: bool,
        /// Allow minting a brand-new session when no session id resolves.
        /// Default is to fail (a wake targets a specific existing agent).
        #[arg(long)]
        allow_new_session: bool,
        /// Pin this wake turn to a specific model id (e.g. `glm-4.6`). Absent =
        /// the daemon's current global model. Lets one pad roster run several
        /// Ocean seats on different models without flipping the daemon default.
        #[arg(long)]
        model: Option<String>,
        /// Named folder-as-agent to run this turn under (e.g. `czar`). Absent =
        /// the daemon's default surface-profile behavior.
        #[arg(long)]
        agent: Option<String>,
        /// Per-turn cap on provider model rounds. Absent = the daemon default.
        #[arg(long)]
        max_turns: Option<u32>,
    },
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct RoutineConfig {
    /// Stable routine id. Used for logs and default launchd labels.
    id: String,
    /// Human-readable purpose.
    description: Option<String>,
    /// Daemon working directory for the turn.
    cwd: PathBuf,
    /// Client type sent to the daemon.
    #[serde(default = "default_client_type")]
    client_type: String,
    /// Optional durable session id file. Created/updated after a successful turn.
    session_file: Option<PathBuf>,
    /// Prompt-injection hook for the scheduled agent turn.
    prompt: String,
    /// Optional project id for daemon project routing.
    project_id: Option<String>,
    /// Request timeout in seconds.
    #[serde(default = "default_timeout_seconds")]
    timeout_seconds: u64,
    /// Optional named folder-agent to run the turn under (e.g. `czar`).
    /// Absent = the daemon's default surface-profile behavior.
    agent: Option<String>,
    /// Optional per-turn cap on provider model rounds. Absent = the daemon
    /// default (`OCEAN_AGENT_MAX_TURNS` / built-in 200).
    max_turns: Option<u32>,
}

fn default_client_type() -> String {
    "heartbeat".into()
}
fn default_timeout_seconds() -> u64 {
    3300
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Run { config } => run_once(&cli.daemon_url, &config).await,
        Command::Init { config, cwd, id } => init_config(&config, &cwd, &id),
        Command::Component {
            config,
            session_id,
            props_only,
        } => print_component(&config, session_id, props_only),
        Command::Launchd {
            config,
            label,
            every_seconds,
            bin,
        } => print_launchd(&cli.daemon_url, &config, label, every_seconds, bin),
        Command::Wake {
            session_id,
            session_file,
            prompt,
            cwd,
            client_type,
            project_id,
            timeout_seconds,
            no_wait,
            allow_new_session,
            model,
            agent,
            max_turns,
        } => {
            let code = wake_once(
                &cli.daemon_url,
                WakeArgs {
                    session_id,
                    session_file,
                    prompt,
                    cwd,
                    client_type,
                    project_id,
                    timeout_seconds,
                    no_wait,
                    allow_new_session,
                    model,
                    agent,
                    max_turns,
                },
            )
            .await
            .unwrap_or_else(|e| {
                eprintln!("wake failed: {e:#}");
                WAKE_FAILED
            });
            std::process::exit(code);
        }
    }
}

/// Adapter exit codes for `wake` (matches the common pad-watcher contract:
/// 0 delivered · 3 deferred/retry-later · everything else failed).
const WAKE_DELIVERED: i32 = 0;
const WAKE_FAILED: i32 = 1;
const WAKE_DEFERRED: i32 = 3;

fn wake_ack_timeout(raw: Option<&str>) -> Duration {
    Duration::from_secs(
        raw.and_then(|value| value.trim().parse().ok())
            .filter(|seconds| *seconds > 0)
            .unwrap_or(300),
    )
}

struct WakeArgs {
    session_id: Option<String>,
    session_file: Option<PathBuf>,
    prompt: String,
    cwd: PathBuf,
    client_type: String,
    project_id: Option<String>,
    timeout_seconds: u64,
    no_wait: bool,
    allow_new_session: bool,
    model: Option<String>,
    agent: Option<String>,
    max_turns: Option<u32>,
}

/// Shared `POST /v1/agent/turns` payload for `run` and `wake`. Optional fields
/// are omitted (never null) when unset, so older daemons ignore them.
fn turn_payload(
    prompt: &str,
    cwd: &Path,
    client_type: &str,
    project_id: Option<&str>,
    session_id: Option<&str>,
    agent: Option<&str>,
    max_turns: Option<u32>,
) -> serde_json::Value {
    let mut body = json!({
        "prompt": prompt,
        "cwd": cwd,
        "client_type": client_type,
    });
    if let Some(project_id) = project_id {
        body["project_id"] = json!(project_id);
    }
    if let Some(session_id) = session_id {
        body["session_id"] = json!(session_id);
    }
    // Named folder-as-agent: the daemon resolves `<agents_root>/<agent>/` and
    // composes that agent's instructions as the system prompt. Omission keeps
    // the daemon's bare default model.
    if let Some(agent) = agent {
        body["agent"] = json!(agent);
    }
    if let Some(max_turns) = max_turns {
        body["max_turns"] = json!(max_turns);
    }
    body
}

async fn wake_once(daemon_url: &str, args: WakeArgs) -> Result<i32> {
    // Resolve the prompt (`-` = stdin so callers can pipe untrusted pad text
    // without shell-quoting games).
    let prompt = if args.prompt == "-" {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)?;
        text
    } else {
        args.prompt.clone()
    };
    if prompt.trim().is_empty() {
        eprintln!("wake: empty prompt");
        return Ok(WAKE_FAILED);
    }

    // Resolve the target session: explicit id wins, else the durable file.
    // A wake addresses a *specific* agent; minting a fresh session silently
    // would "deliver" the nudge to nobody, so that needs explicit opt-in.
    let session_path = args.session_file.clone().map(expand_home);
    let session_id = args
        .session_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            session_path
                .as_ref()
                .and_then(|p| fs::read_to_string(p).ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
    if session_id.is_none() && !args.allow_new_session {
        eprintln!("wake: no session id resolved (pass --session-id/--session-file, or --allow-new-session)");
        return Ok(WAKE_FAILED);
    }

    // The POST is fire-and-ack (202 + status Running), so the HTTP client only
    // needs a short request timeout; turn completion is awaited separately on
    // the SSE stream below.
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;
    let base = daemon_url.trim_end_matches('/');
    let health = format!("{base}/health");
    if let Err(e) = client
        .get(&health)
        .send()
        .await
        .and_then(|r| r.error_for_status())
    {
        eprintln!("wake: daemon not healthy at {health}: {e}");
        return Ok(WAKE_FAILED);
    }

    let mut body = turn_payload(
        &prompt,
        &args.cwd,
        &args.client_type,
        args.project_id.as_deref(),
        session_id.as_deref(),
        args.agent.as_deref(),
        args.max_turns,
    );
    // Per-seat model: the daemon treats an explicit model_id as a hard pin for
    // this turn (a bad alias fails cleanly rather than silently substituting).
    if let Some(model) = args.model.as_deref() {
        match preflight_model(&client, base, model).await {
            Ok(route) => body["model_id"] = json!(route),
            Err(error) => {
                eprintln!("wake: model preflight failed ({error})");
                return Ok(WAKE_FAILED);
            }
        }
    }

    let url = format!("{base}/v1/agent/turns");
    eprintln!(
        "[{}] wake → {url} (session {})",
        chrono::Utc::now().to_rfc3339(),
        session_id.as_deref().unwrap_or("<new>")
    );
    // The admission ACK can take longer than the health probe.
    let ack_timeout = std::env::var("OCEAN_HEARTBEAT_TIMEOUT_SECS").ok();
    let response = client
        .post(&url)
        .timeout(wake_ack_timeout(ack_timeout.as_deref()))
        .json(&body)
        .send()
        .await?;
    // Backpressure is a defer, not a failure: the daemon sheds load with 429
    // and an honest busy body; the caller's gate stays open for a retry.
    if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        eprintln!("wake: daemon at capacity (429); deferring");
        return Ok(WAKE_DEFERRED);
    }
    let status = response.status();
    let ack: serde_json::Value = response.json().await.unwrap_or_default();
    let ok = ack.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    if !status.is_success() || !ok {
        let error = ack.get("error").and_then(|v| v.as_str()).unwrap_or("");
        // A 400 may quote an agent's name, and the same turn is refused again.
        if status != reqwest::StatusCode::BAD_REQUEST
            && (error.contains("busy") || error.contains("capacity"))
        {
            eprintln!("wake: daemon busy: {error}; deferring");
            return Ok(WAKE_DEFERRED);
        }
        eprintln!("wake: turn rejected ({status}): {error}");
        return Ok(WAKE_FAILED);
    }

    let turn_id = ack
        .get("turn_id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let acked_session = ack
        .get("session_id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    // Persist the (possibly daemon-minted) session id for the next wake.
    if let (Some(path), false) = (session_path.as_ref(), acked_session.is_empty()) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, format!("{acked_session}\n"));
    }

    if args.no_wait {
        println!("{}", serde_json::to_string_pretty(&ack)?);
        return Ok(WAKE_DELIVERED);
    }

    // Wait for THIS turn's TurnFinished on the session-scoped event stream.
    // A wait timeout is a defer (the agent may legitimately still be working);
    // a Failed status is a hard failure.
    match tokio::time::timeout(
        Duration::from_secs(args.timeout_seconds),
        wait_for_turn_finished(base, &acked_session, &turn_id),
    )
    .await
    {
        Ok(Ok(true)) => {
            println!("{}", serde_json::to_string_pretty(&ack)?);
            Ok(WAKE_DELIVERED)
        }
        Ok(Ok(false)) => {
            eprintln!("wake: turn {turn_id} finished with status=failed");
            Ok(WAKE_FAILED)
        }
        Ok(Err(e)) => {
            eprintln!("wake: event stream error while waiting: {e:#}");
            Ok(WAKE_FAILED)
        }
        Err(_) => {
            eprintln!(
                "wake: turn {turn_id} still running after {}s; deferring",
                args.timeout_seconds
            );
            Ok(WAKE_DEFERRED)
        }
    }
}

/// Stream `/v1/agent/events?session_id=…&replay=1` until `turn_id`'s `turn_finished`
/// frame arrives. Returns `true` iff the turn completed successfully.
async fn wait_for_turn_finished(base: &str, session_id: &str, turn_id: &str) -> Result<bool> {
    // No overall client timeout here — the SSE connection is long-lived; the
    // caller bounds the wait with `tokio::time::timeout`.
    let client = reqwest::Client::builder().build()?;
    // The turn can finish before its admission ACK reaches us. Replay the
    // session history so that its terminal event cannot be missed in that gap.
    let url = format!("{base}/v1/agent/events?session_id={session_id}&replay=1");
    let mut response = client
        .get(&url)
        .send()
        .await?
        .error_for_status()
        .with_context(|| format!("subscribe {url}"))?;

    let mut buf = String::new();
    while let Some(chunk) = response.chunk().await? {
        buf.push_str(&String::from_utf8_lossy(&chunk));
        // Consume complete SSE lines; keep the trailing partial line buffered.
        while let Some(pos) = buf.find('\n') {
            let line = buf[..pos].trim_end_matches('\r').to_string();
            buf.drain(..=pos);
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let Ok(event) = serde_json::from_str::<serde_json::Value>(data.trim()) else {
                continue;
            };
            let is_finished = event
                .get("type")
                .and_then(|v| v.as_str())
                .map(|t| t.eq_ignore_ascii_case("turn_finished"))
                .unwrap_or(false);
            if !is_finished {
                continue;
            }
            if event.get("turn_id").and_then(|v| v.as_str()) != Some(turn_id) {
                continue;
            }
            let Some(status) = event.get("status").and_then(|v| v.as_str()) else {
                continue;
            };
            if status.eq_ignore_ascii_case("running") {
                continue;
            }
            return Ok(status.eq_ignore_ascii_case("completed"));
        }
    }
    anyhow::bail!("event stream ended before turn {turn_id} finished")
}

#[derive(Deserialize)]
struct ModelCatalog {
    #[serde(default)]
    models: Vec<ModelCatalogEntry>,
    #[serde(default)]
    routes: Vec<ModelCatalogEntry>,
    /// What each provider that is a program says about its login.
    #[serde(default)]
    native_cli_status: HashMap<String, String>,
}

#[derive(Deserialize)]
struct ModelCatalogEntry {
    id: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    ready: bool,
    /// The end of a provider's limit. The turn can go on with another login or model.
    #[serde(default)]
    ready_again_at: Option<i64>,
}

async fn preflight_model(client: &reqwest::Client, base: &str, model: &str) -> Result<String> {
    let catalog = client
        .get(format!("{base}/v1/models"))
        .send()
        .await?
        .error_for_status()?
        .json::<ModelCatalog>()
        .await?;
    ready_model_route(&catalog, model)
}

fn ready_model_route(catalog: &ModelCatalog, model: &str) -> Result<String> {
    let choices = if catalog.routes.is_empty() {
        &catalog.models
    } else {
        &catalog.routes
    };
    let matched = choices.iter().find(|entry| entry.id == model).or_else(|| {
        choices
            .iter()
            .find(|entry| entry.aliases.iter().any(|alias| alias == model))
    });
    if let Some(entry) = matched {
        // The daemon tries a program that is slow to answer if nothing else is ready.
        let provider = entry
            .id
            .split_once('/')
            .map_or("", |(provider, _)| provider);
        let status = catalog.native_cli_status.get(provider);
        let slow = status.is_some_and(|status| status == "no answer");
        if entry.ready || entry.ready_again_at.is_some() || slow {
            return Ok(entry.id.clone());
        }
        let ready: Vec<_> = choices
            .iter()
            .filter(|entry| entry.ready)
            .map(|entry| entry.id.as_str())
            .collect();
        if ready.is_empty() {
            anyhow::bail!("model `{model}` is unavailable and no models are ready");
        }
        anyhow::bail!(
            "model `{model}` is unavailable. Ready models: {}",
            ready.join(", ")
        );
    }
    let valid: Vec<_> = choices.iter().map(|entry| entry.id.as_str()).collect();
    if let Some(nearest) = nearest_model(model, &valid) {
        anyhow::bail!("unknown model `{model}`. Did you mean `{nearest}`?");
    }
    if valid.is_empty() {
        anyhow::bail!("model `{model}`: daemon returned an empty model catalog");
    }
    anyhow::bail!(
        "unknown model `{model}`. Valid models: {}",
        valid.join(", ")
    );
}

fn nearest_model<'a>(query: &str, candidates: &[&'a str]) -> Option<&'a str> {
    let q = query.to_lowercase();
    candidates
        .iter()
        .filter_map(|c| {
            let dist = levenshtein(&q, &c.to_lowercase());
            let max_len = q.chars().count().max(c.chars().count());
            // Only suggest if the distance is at most 3/4 the longer length.
            if max_len > 0 && dist * 4 <= max_len * 3 {
                Some((dist, *c))
            } else {
                None
            }
        })
        .min_by_key(|(d, _)| *d)
        .map(|(_, c)| c)
}

/// Levenshtein (edit) distance between two strings.
fn levenshtein(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let n = a_chars.len();
    let m = b_chars.len();
    if n == 0 {
        return m;
    }
    if m == 0 {
        return n;
    }
    let mut prev: Vec<usize> = (0..=m).collect();
    let mut curr = vec![0usize; m + 1];
    for i in 1..=n {
        curr[0] = i;
        for j in 1..=m {
            let cost = if a_chars[i - 1] == b_chars[j - 1] {
                0
            } else {
                1
            };
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[m]
}

async fn run_once(daemon_url: &str, path: &Path) -> Result<()> {
    let cfg: RoutineConfig = load_config(path)?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(cfg.timeout_seconds))
        .build()?;

    let health = format!("{}/health", daemon_url.trim_end_matches('/'));
    client
        .get(&health)
        .send()
        .await?
        .error_for_status()
        .with_context(|| format!("daemon not healthy at {health}"))?;

    let mut body = turn_payload(
        &cfg.prompt,
        &cfg.cwd,
        &cfg.client_type,
        cfg.project_id.as_deref(),
        None,
        cfg.agent.as_deref(),
        cfg.max_turns,
    );
    if let Some(session_file) = cfg
        .session_file
        .as_ref()
        .cloned()
        .map(expand_home)
        .filter(|p| p.exists())
    {
        let sid = fs::read_to_string(&session_file)
            .unwrap_or_default()
            .trim()
            .to_string();
        if !sid.is_empty() {
            body["session_id"] = json!(sid);
        }
    }

    let url = format!("{}/v1/agent/turns", daemon_url.trim_end_matches('/'));
    eprintln!(
        "[{}] posting routine={} to {url}",
        chrono::Utc::now().to_rfc3339(),
        cfg.id
    );
    let response = client.post(&url).json(&body).send().await?;
    let status = response.status();
    if !status.is_success() {
        let refusal: serde_json::Value = response.json().await.unwrap_or_default();
        let error = refusal["error"].as_str().unwrap_or("");
        anyhow::bail!("turn rejected ({status}): {error}");
    }
    let response: serde_json::Value = response.json().await?;

    if let (Some(session_file), Some(session_id)) = (
        cfg.session_file.map(expand_home),
        response.get("session_id").and_then(|v| v.as_str()),
    ) {
        if let Some(parent) = session_file.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&session_file, format!("{session_id}\n"))?;
    }

    println!("{}", serde_json::to_string_pretty(&response)?);
    Ok(())
}

fn load_config(path: &Path) -> Result<RoutineConfig> {
    toml::from_str(
        &fs::read_to_string(path).with_context(|| format!("read config {}", path.display()))?,
    )
    .with_context(|| format!("parse config {}", path.display()))
}

fn print_component(path: &Path, session_id: Option<String>, props_only: bool) -> Result<()> {
    let cfg = load_config(path)?;
    let state = routine_state(&cfg);
    let props = json!({
        "stats": [
            {"label": "Routine", "value": cfg.id, "trend": "flat"},
            {"label": "Cadence", "value": "scheduled", "trend": "flat"},
            {"label": "Session", "value": state.session_status, "trend": "flat"},
            {"label": "Mode", "value": cfg.client_type, "trend": "flat"}
        ]
    });
    let component = json!({
        "id": format!("heartbeat:{}", cfg.id),
        "kind": "stat",
        "props": props,
        "replace": true,
        "metadata": {
            "routine_id": cfg.id,
            "description": cfg.description,
            "cwd": cfg.cwd,
            "session_file": state.session_file,
            "last_session_id": state.last_session_id,
            "timeout_seconds": cfg.timeout_seconds,
            "project_id": cfg.project_id
        }
    });

    if props_only {
        println!("{}", serde_json::to_string_pretty(&component)?);
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "type": "component_render",
                "session_id": session_id.unwrap_or_else(|| "heartbeat-dashboard".into()),
                "component_id": component["id"],
                "kind": component["kind"],
                "props": component["props"],
                "replace": component["replace"],
                "metadata": component["metadata"]
            }))?
        );
    }
    Ok(())
}

struct RoutineState {
    session_file: Option<String>,
    last_session_id: Option<String>,
    session_status: String,
}

fn routine_state(cfg: &RoutineConfig) -> RoutineState {
    let session_path = cfg.session_file.as_ref().cloned().map(expand_home);
    let last_session_id = session_path
        .as_ref()
        .and_then(|p| fs::read_to_string(p).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let session_status = if last_session_id.is_some() {
        "linked"
    } else {
        "new"
    }
    .to_string();
    RoutineState {
        session_file: session_path.map(|p| p.display().to_string()),
        last_session_id,
        session_status,
    }
}

fn expand_home(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if s == "~" {
        return std::env::var_os("HOME").map(PathBuf::from).unwrap_or(path);
    }
    if let Some(rest) = s.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    path
}

fn init_config(path: &Path, cwd: &Path, id: &str) -> Result<()> {
    let cfg = RoutineConfig {
        id: id.into(),
        description: Some("Ocean OS docs-site heartbeat: one small documentation slice per run.".into()),
        cwd: cwd.to_path_buf(),
        client_type: "heartbeat-cron".into(),
        session_file: Some(PathBuf::from("~/.local/state/ocean-heartbeat/ocean-site-docs.session")),
        prompt: "Heartbeat: resume work on the Ocean OS documentation website in docs/ocean-os-site.\n\nRules:\n- Work in ONE small slice only.\n- Inspect the current site and repo state first.\n- Prefer the next incomplete docs page in order.\n- Ground claims in current repo files.\n- After edits, launch or leave a clear file:// URL.".into(),
        project_id: None,
        timeout_seconds: default_timeout_seconds(),
        agent: None,
        max_turns: None,
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut sample = toml::to_string_pretty(&cfg)?;
    sample.push_str(&init_sample_optional_keys());
    fs::write(path, sample)?;
    eprintln!("wrote {}", path.display());
    Ok(())
}

/// Trailing comments in the starter TOML so the sample mentions the optional
/// `agent`/`max_turns` keys even though `init` leaves them unset (follow-up to #1605).
fn init_sample_optional_keys() -> String {
    "# Optional keys; omit both to keep the daemon defaults.\n\
     # agent = \"czar\"    # named folder-as-agent to run the turn under\n\
     # max_turns = 200    # per-turn cap on provider model rounds\n"
        .into()
}

fn print_launchd(
    daemon_url: &str,
    config: &Path,
    label: Option<String>,
    every_seconds: Option<u64>,
    bin: Option<PathBuf>,
) -> Result<()> {
    let cfg: RoutineConfig = toml::from_str(&fs::read_to_string(config)?)?;
    let label = label.unwrap_or_else(|| format!("dev.risingtides.{}", cfg.id));
    let every = every_seconds.unwrap_or(3600);
    let bin = bin.unwrap_or_else(|| PathBuf::from("/usr/local/bin/ocean-heartbeat"));
    let stdout = format!(
        "{}/.local/state/ocean-heartbeat/{}.out",
        std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()),
        cfg.id
    );
    let stderr = format!(
        "{}/.local/state/ocean-heartbeat/{}.err",
        std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()),
        cfg.id
    );
    println!(
        "{}",
        launchd_plist(&label, &bin, config, every, daemon_url, &stdout, &stderr)
    );
    Ok(())
}

fn launchd_plist(
    label: &str,
    bin: &Path,
    config: &Path,
    every: u64,
    daemon_url: &str,
    stdout: &str,
    stderr: &str,
) -> String {
    let label = xml_escape(label);
    let bin = xml_escape(&bin.display().to_string());
    let config = xml_escape(&config.display().to_string());
    let daemon_url = xml_escape(daemon_url);
    let stdout = xml_escape(stdout);
    let stderr = xml_escape(stderr);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
    <string>--daemon-url</string><string>{}</string>
    <string>run</string>
    <string>--config</string><string>{}</string>
  </array>
  <key>StartInterval</key><integer>{}</integer>
  <key>RunAtLoad</key><false/>
  <key>StandardOutPath</key><string>{}</string>
  <key>StandardErrorPath</key><string>{}</string>
</dict>
</plist>"#,
        label, bin, daemon_url, config, every, stdout, stderr
    )
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    static HOME_ENV_LOCK: Mutex<()> = Mutex::new(());

    struct HomeGuard(Option<std::ffi::OsString>);

    impl HomeGuard {
        fn set(home: &Path) -> Self {
            let previous = std::env::var_os("HOME");
            std::env::set_var("HOME", home);
            Self(previous)
        }
    }

    impl Drop for HomeGuard {
        fn drop(&mut self) {
            match self.0.take() {
                Some(home) => std::env::set_var("HOME", home),
                None => std::env::remove_var("HOME"),
            }
        }
    }

    fn temporary_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "ocean-heartbeat-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn routine_with_session_file(session_file: Option<PathBuf>) -> RoutineConfig {
        RoutineConfig {
            id: "unit".into(),
            description: None,
            cwd: PathBuf::from("/"),
            client_type: default_client_type(),
            session_file,
            prompt: "unit".into(),
            project_id: None,
            timeout_seconds: default_timeout_seconds(),
            agent: None,
            max_turns: None,
        }
    }

    #[test]
    fn default_client_type_is_heartbeat() {
        assert_eq!(default_client_type(), "heartbeat");
    }

    #[test]
    fn routine_config_parses_optional_agent_and_max_turns() {
        let cfg: RoutineConfig = toml::from_str(
            "id = \"unit\"\ncwd = \"/\"\nprompt = \"hi\"\nagent = \"czar-antigravity\"\nmax_turns = 12\n",
        )
        .unwrap();
        assert_eq!(cfg.agent.as_deref(), Some("czar-antigravity"));
        assert_eq!(cfg.max_turns, Some(12));

        // Back-compat: configs without the fields still parse.
        let cfg: RoutineConfig =
            toml::from_str("id = \"unit\"\ncwd = \"/\"\nprompt = \"hi\"\n").unwrap();
        assert_eq!(cfg.agent, None);
        assert_eq!(cfg.max_turns, None);
    }

    #[test]
    fn run_payload_includes_agent_and_max_turns_from_config() {
        let cfg: RoutineConfig = toml::from_str(
            "id = \"unit\"\ncwd = \"/\"\nprompt = \"hi\"\nagent = \"czar\"\nmax_turns = 3\n",
        )
        .unwrap();
        let body = turn_payload(
            &cfg.prompt,
            &cfg.cwd,
            &cfg.client_type,
            cfg.project_id.as_deref(),
            None,
            cfg.agent.as_deref(),
            cfg.max_turns,
        );
        assert_eq!(body["agent"], "czar");
        assert_eq!(body["max_turns"], 3);
    }

    #[test]
    fn wake_payload_includes_agent_and_max_turns_from_args() {
        let args = WakeArgs {
            session_id: Some("s-9".into()),
            session_file: None,
            prompt: "hi".into(),
            cwd: PathBuf::from("/"),
            client_type: "wake".into(),
            project_id: None,
            timeout_seconds: 60,
            no_wait: true,
            allow_new_session: false,
            model: None,
            agent: Some("czar-antigravity".into()),
            max_turns: Some(5),
        };
        let body = turn_payload(
            &args.prompt,
            &args.cwd,
            &args.client_type,
            args.project_id.as_deref(),
            args.session_id.as_deref(),
            args.agent.as_deref(),
            args.max_turns,
        );
        assert_eq!(body["agent"], "czar-antigravity");
        assert_eq!(body["max_turns"], 5);
        assert_eq!(body["session_id"], "s-9");
    }

    #[test]
    fn init_sample_mentions_agent_and_max_turns_and_still_parses() {
        let path = temporary_path("init-sample");
        init_config(&path, &PathBuf::from("/"), "unit").unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("agent"));
        assert!(text.contains("max_turns"));
        let cfg: RoutineConfig = toml::from_str(&text).unwrap();
        assert_eq!(cfg.agent, None);
        assert_eq!(cfg.max_turns, None);
        fs::remove_file(&path).ok();
    }

    #[test]
    fn wake_payload_omits_agent_and_max_turns_when_unset() {
        let args = WakeArgs {
            session_id: None,
            session_file: None,
            prompt: "hi".into(),
            cwd: PathBuf::from("/"),
            client_type: "wake".into(),
            project_id: None,
            timeout_seconds: 60,
            no_wait: true,
            allow_new_session: true,
            model: None,
            agent: None,
            max_turns: None,
        };
        let body = turn_payload(
            &args.prompt,
            &args.cwd,
            &args.client_type,
            args.project_id.as_deref(),
            None,
            args.agent.as_deref(),
            args.max_turns,
        );
        assert!(body.get("agent").is_none());
        assert!(body.get("max_turns").is_none());
    }

    #[test]
    fn routine_state_without_session_file_is_new() {
        let state = routine_state(&routine_with_session_file(None));
        assert_eq!(state.session_file, None);
        assert_eq!(state.last_session_id, None);
        assert_eq!(state.session_status, "new");
    }

    #[test]
    fn routine_state_missing_or_empty_session_file_is_new() {
        let missing = temporary_path("routine-state-missing");
        let state = routine_state(&routine_with_session_file(Some(missing.clone())));
        assert_eq!(state.session_file, Some(missing.display().to_string()));
        assert_eq!(state.last_session_id, None);
        assert_eq!(state.session_status, "new");

        let empty = temporary_path("routine-state-empty");
        fs::write(&empty, "  \n").unwrap();
        let state = routine_state(&routine_with_session_file(Some(empty.clone())));
        let _ = fs::remove_file(&empty);
        assert_eq!(state.last_session_id, None);
        assert_eq!(state.session_status, "new");
    }

    #[test]
    fn routine_state_populated_session_file_is_linked_and_trimmed() {
        let path = temporary_path("routine-state-linked");
        fs::write(&path, "  session-123\n").unwrap();
        let state = routine_state(&routine_with_session_file(Some(path.clone())));
        let _ = fs::remove_file(&path);
        assert_eq!(state.session_file, Some(path.display().to_string()));
        assert_eq!(state.last_session_id.as_deref(), Some("session-123"));
        assert_eq!(state.session_status, "linked");
    }

    #[test]
    fn levenshtein_handles_basic_and_non_ascii_edits() {
        assert_eq!(levenshtein("", "abc"), 3);
        assert_eq!(levenshtein("same", "same"), 0);
        assert_eq!(levenshtein("cat", "cart"), 1);
        assert_eq!(levenshtein("cart", "cat"), 1);
        assert_eq!(levenshtein("cat", "cut"), 1);
        assert_eq!(levenshtein("café", "cafe"), 1);
    }

    #[test]
    fn nearest_model_picks_closest_candidate_case_insensitively() {
        let candidates = ["openai/gpt-4o", "anthropic/claude-sonnet"];
        assert_eq!(
            nearest_model("openai/gpt-4", &candidates),
            Some("openai/gpt-4o")
        );
        assert_eq!(
            nearest_model("OPENAI/GPT-4O", &candidates),
            Some("openai/gpt-4o")
        );
    }

    #[test]
    fn nearest_model_rejects_candidates_past_threshold() {
        assert_eq!(nearest_model("abcd", &["wxyz"]), None);
    }

    #[test]
    fn nearest_model_threshold_counts_chars_not_utf8_bytes() {
        assert_eq!(nearest_model("éééé", &["àààx"]), None);
    }

    #[test]
    fn expand_home_handles_home_relative_and_unrelated_paths() {
        let _lock = HOME_ENV_LOCK.lock().unwrap();
        let home = temporary_path("home");
        let _home = HomeGuard::set(&home);

        assert_eq!(expand_home(PathBuf::from("~")), home);
        assert_eq!(
            expand_home(PathBuf::from("~/models/config")),
            home.join("models/config")
        );
        assert_eq!(
            expand_home(PathBuf::from("models/config")),
            PathBuf::from("models/config")
        );
    }

    #[test]
    fn init_config_round_trips_through_load_config() {
        let directory = temporary_path("config");
        let path = directory.join("routine.toml");
        let cwd = PathBuf::from("/tmp/ocean-heartbeat-workspace");

        init_config(&path, &cwd, "daily-docs").unwrap();
        let config = load_config(&path).unwrap();

        assert_eq!(config.id, "daily-docs");
        assert_eq!(config.cwd, cwd);
        assert_eq!(config.timeout_seconds, default_timeout_seconds());

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn xml_escape_escapes_all_five_entities_ampersand_first() {
        assert_eq!(xml_escape("plain/path"), "plain/path");
        assert_eq!(xml_escape("a&b"), "a&amp;b");
        assert_eq!(xml_escape("<x>"), "&lt;x&gt;");
        assert_eq!(xml_escape("\"q\""), "&quot;q&quot;");
        assert_eq!(xml_escape("it's"), "it&apos;s");
        // `&` must be replaced before the entities whose names it introduces,
        // so pre-escaped text is never double-decoded.
        assert_eq!(xml_escape("&lt;"), "&amp;lt;");
        assert_eq!(xml_escape("http://h:1/?a=1&b=2"), "http://h:1/?a=1&amp;b=2");
        assert_eq!(xml_escape("ü&"), "ü&amp;");
    }

    #[test]
    fn launchd_plist_escapes_xml_values() {
        let plist = launchd_plist(
            "dev.ocean.r&d<heartbeat>",
            Path::new("/opt/R&D/<ocean>/\"heartbeat\"'bin"),
            Path::new("/tmp/R&D/<heartbeat>.toml"),
            60,
            "http://localhost:4780/?left=1&right=<two>",
            "/tmp/R&D/<heartbeat>.out",
            "/tmp/R&D/\"heartbeat\"'err",
        );

        assert!(plist.contains("dev.ocean.r&amp;d&lt;heartbeat&gt;"));
        assert!(plist.contains("/tmp/R&amp;D/&lt;heartbeat&gt;.toml"));
        assert!(plist.contains("&quot;heartbeat&quot;&apos;bin"));
        assert!(plist.contains("?left=1&amp;right=&lt;two&gt;"));
        assert!(plist.contains("&quot;heartbeat&quot;&apos;err"));

        let without_entities = ["&amp;", "&lt;", "&gt;", "&quot;", "&apos;"]
            .into_iter()
            .fold(plist, |xml, entity| xml.replace(entity, ""));
        assert!(!without_entities.contains('&'));
    }

    #[test]
    fn preflight_prefers_qualified_routes_and_rejects_unready_or_unknown_models() {
        let catalog: ModelCatalog = serde_json::from_value(json!({
            "models": [{"id": "legacy-only", "ready": true}],
            "routes": [
                {"id": "ollama/example:tag", "ready": true},
                {"id": "openai/example", "aliases": ["example"], "ready": false},
                {"id": "kimi/example", "aliases": ["kimi-alias"], "ready": true}
            ],
        }))
        .unwrap();
        assert_eq!(
            ready_model_route(&catalog, "ollama/example:tag").unwrap(),
            "ollama/example:tag"
        );
        assert_eq!(
            ready_model_route(&catalog, "kimi-alias").unwrap(),
            "kimi/example"
        );
        assert!(ready_model_route(&catalog, "example")
            .unwrap_err()
            .to_string()
            .contains("unavailable"));
        assert!(ready_model_route(&catalog, "ollama/exampl:tag")
            .unwrap_err()
            .to_string()
            .contains("ollama/example:tag"));
        assert!(ready_model_route(&catalog, "legacy-only").is_err());

        let legacy: ModelCatalog = serde_json::from_value(json!({
            "models": [{"id": "legacy-only", "ready": true}]
        }))
        .unwrap();
        assert_eq!(
            ready_model_route(&legacy, "legacy-only").unwrap(),
            "legacy-only"
        );
    }

    /// A weekly limit lasts for days, and the turn can run elsewhere meanwhile.
    #[test]
    fn preflight_leaves_a_model_at_its_limit_to_the_turn() {
        let catalog: ModelCatalog = serde_json::from_value(json!({"routes": [{
            "id": "openai/example",
            "ready": false,
            "unready_reason": "quota_exhausted",
            "ready_again_at": 1_900_000_000,
        }]}))
        .unwrap();
        let route = ready_model_route(&catalog, "openai/example").unwrap();
        assert_eq!(route, "openai/example");

        let catalog = |status: &str| {
            let catalog = json!({
                "routes": [{"id": "grok/example", "ready": false}],
                "native_cli_status": {"grok": status},
            });
            serde_json::from_value::<ModelCatalog>(catalog).unwrap()
        };
        assert!(ready_model_route(&catalog("no answer"), "grok/example").is_ok());
        assert!(ready_model_route(&catalog("not signed in"), "grok/example").is_err());
    }

    /// Answer these requests in order: request line, status, content type, body.
    async fn serve_script(listener: TcpListener, script: &[(&str, &str, &str, &str)]) {
        for (request_line, status_line, content_type, body) in script {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            // Read the headers without assuming a TCP packet boundary.
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
            }
            let headers = String::from_utf8(request).unwrap();
            assert_eq!(headers.lines().next().unwrap(), *request_line);
            let content_length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            let mut body_bytes = vec![0; content_length];
            socket.read_exact(&mut body_bytes).await.unwrap();
            let response = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    }

    fn wake_args(agent: Option<&str>) -> WakeArgs {
        WakeArgs {
            session_id: Some("wake-session".into()),
            session_file: None,
            prompt: "wake".into(),
            cwd: PathBuf::from("."),
            client_type: "wake".into(),
            project_id: None,
            timeout_seconds: 2,
            no_wait: false,
            allow_new_session: false,
            model: None,
            agent: agent.map(Into::into),
            max_turns: None,
        }
    }

    #[tokio::test]
    async fn a_refused_agent_name_fails_with_the_daemons_reason() {
        const REFUSED: &str = r#"{"ok":false,"error":"named_agent_unavailable: no agent \"desk\" under agents root; installed agents: busy-desk"}"#;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let health = ("GET /health HTTP/1.1", "200 OK", "application/json", "{}");
            let refused = (
                "POST /v1/agent/turns HTTP/1.1",
                "400 Bad Request",
                "application/json",
                REFUSED,
            );
            serve_script(listener, &[health, refused, health, refused]).await;
        });

        let config = temporary_path("refused-agent");
        fs::write(
            &config,
            "id = 'desk'\ncwd = '/'\nprompt = 'hi'\nagent = 'desk'",
        )
        .unwrap();
        let error = run_once(&base, &config).await.unwrap_err().to_string();
        fs::remove_file(&config).unwrap();
        assert!(error.ends_with("installed agents: busy-desk"), "{error}");
        // The name in that list must not read as a busy daemon.
        let woken = wake_once(&base, wake_args(Some("desk"))).await.unwrap();
        assert_eq!(woken, WAKE_FAILED);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn wake_replays_turns_finished_before_subscription() {
        for (status, expected) in [("completed", WAKE_DELIVERED), ("failed", WAKE_FAILED)] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            // The terminal event already exists before the admission ACK is
            // returned. Include unrelated history to check turn-id filtering.
            let events = format!(
                "data: {{\"type\":\"turn_finished\",\"turn_id\":\"older-turn\",\"status\":\"failed\"}}\n\n\
                 data: {{\"type\":\"turn_finished\",\"turn_id\":\"wake-turn\",\"status\":\"running\"}}\n\n\
                 data: {{\"type\":\"turn_finished\",\"turn_id\":\"wake-turn\",\"status\":\"{status}\"}}\n\n"
            );
            let server = tokio::spawn(async move {
                let script = [
                    ("GET /health HTTP/1.1", "200 OK", "application/json", "{}"),
                    (
                        "POST /v1/agent/turns HTTP/1.1",
                        "202 Accepted",
                        "application/json",
                        r#"{"ok":true,"session_id":"wake-session","turn_id":"wake-turn"}"#,
                    ),
                    (
                        "GET /v1/agent/events?session_id=wake-session&replay=1 HTTP/1.1",
                        "200 OK",
                        "text/event-stream",
                        events.as_str(),
                    ),
                ];
                serve_script(listener, &script).await;
            });
            let result =
                tokio::time::timeout(Duration::from_secs(5), wake_once(&base, wake_args(None)))
                    .await
                    .unwrap()
                    .unwrap();
            server.await.unwrap();
            assert_eq!(result, expected, "terminal status {status}");
        }
    }

    #[test]
    fn wake_ack_timeout_defaults_and_accepts_positive_overrides() {
        assert_eq!(wake_ack_timeout(None), Duration::from_secs(300));
        assert_eq!(wake_ack_timeout(Some(" 45 ")), Duration::from_secs(45));
        for invalid in ["0", "", "invalid"] {
            assert_eq!(wake_ack_timeout(Some(invalid)), Duration::from_secs(300));
        }
    }
}
