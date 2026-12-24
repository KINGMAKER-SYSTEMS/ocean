//! `ocean onboard`: checks a bedrock API token and prints what to set.

use std::io::{IsTerminal, Write};

use anyhow::Context;

use crate::Daemon;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// ocean-bedrock base URL (e.g. http://localhost:8080). Prompted if absent.
    #[arg(long, env = "OCEAN_BEDROCK_URL")]
    bedrock_url: Option<String>,
    /// The bedrock API token (admin issues via `npm run token:create`).
    /// Prompted if absent.
    #[arg(long, env = "OCEAN_BEDROCK_TOKEN")]
    token: Option<String>,
}

pub(crate) async fn run(daemon: &Daemon<'_>, args: Args) -> anyhow::Result<()> {
    let Args { bedrock_url, token } = args;
    let bedrock_url = resolve_or_prompt(
        bedrock_url,
        "ocean-bedrock URL (e.g. http://localhost:8080)",
    )?;
    let token = resolve_or_prompt(token, "bedrock API token")?;
    let url = format!("{}/api/v1/info", bedrock_url.trim_end_matches('/'));
    let resp = daemon
        .client
        .get(&url)
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
        .with_context(|| format!("GET {url} (is ocean-bedrock running / URL right?)"))?;
    let status = resp.status();
    let body: serde_json::Value = resp.json().await.context("read bedrock /info response")?;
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
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn resolve_or_prompt_uses_provided_value_trimmed() {
        // A supplied value is used verbatim (trimmed) without touching stdin.
        assert_eq!(
            resolve_or_prompt(Some("  http://localhost:8080  ".into()), "url").unwrap(),
            "http://localhost:8080"
        );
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
}
