//! `ocean doctor`: one line per check, with what is wrong and how to fix it. It
//! only reads, and works without a daemon.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use ocean_agent::Settings;
use ocean_store::places::{self, Places};
use ocean_store::snapshot::{finished, last_check, refuse_unfinished_restore};
use serde::Serialize;
use serde_json::{json, Value};

use super::restore::places;
use crate::{ago, Daemon};

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod jobs;
mod walls;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Print JSON.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    topic: Option<Topic>,
}

#[derive(Debug, Clone, Copy, clap::Subcommand)]
enum Topic {
    /// Show what walls around the factory's commands would have blocked.
    Walls,
}

/// Also the exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Ok = 0,
    Warn = 1,
    Fail = 2,
}

#[derive(Debug, PartialEq, Serialize)]
struct Finding {
    check: &'static str,
    status: Status,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    fix: Option<String>,
}

fn ok(check: &'static str, message: impl Into<String>) -> Finding {
    Finding {
        check,
        status: Status::Ok,
        message: message.into(),
        fix: None,
    }
}

fn warn(check: &'static str, message: impl Into<String>, fix: impl Into<String>) -> Finding {
    Finding {
        status: Status::Warn,
        fix: Some(fix.into()),
        ..ok(check, message)
    }
}

fn fail(check: &'static str, message: impl Into<String>, fix: impl Into<String>) -> Finding {
    Finding {
        status: Status::Fail,
        ..warn(check, message, fix)
    }
}

pub(crate) async fn run(
    daemon: &Daemon<'_>,
    revision: Option<&'static str>,
    args: Args,
) -> Result<ExitCode> {
    if let Some(Topic::Walls) = args.topic {
        return walls::show(args.json);
    }
    let health = health(daemon).await;
    let mut findings = vec![answers(daemon.base, &health)];
    let running = health.as_ref().ok().and_then(|health| {
        let revision = health["revision"].as_str()?;
        Some(revision.to_owned())
    });
    // Usually both are the same build.
    let programs = [
        ("ocean", revision.map(str::to_owned)),
        ("the daemon", running),
    ];
    let mut compared: Vec<(String, Result<Value>)> = Vec::new();
    for (program, revision) in programs {
        let Some(revision) = revision else { continue };
        if !compared.iter().any(|(known, _)| *known == revision) {
            let main = compare_with_main(&daemon.client, &revision).await;
            compared.push((revision.clone(), main));
        }
        let main = compared.iter().find(|(known, _)| *known == revision);
        findings.extend(main.map(|(_, main)| version(program, &revision, main)));
    }
    // Reads of files and of the keychain, and other programs.
    findings.extend(tokio::task::spawn_blocking(local).await??);

    let status = findings.iter().map(|finding| finding.status).max();
    let status = status.unwrap_or(Status::Ok);
    if args.json {
        let all = json!({ "status": status, "checks": findings });
        println!("{}", serde_json::to_string_pretty(&all)?);
    } else {
        for finding in findings {
            println!("{}", line(&finding));
        }
    }
    Ok(ExitCode::from(status as u8))
}

fn line(finding: &Finding) -> String {
    let status = match finding.status {
        Status::Ok => "ok",
        Status::Warn => "warn",
        Status::Fail => "fail",
    };
    let fix = finding.fix.as_ref().map(|fix| format!(". Fix: {fix}"));
    format!(
        "{status:<4}  {:<9}  {}{}",
        finding.check,
        finding.message,
        fix.unwrap_or_default()
    )
}

/// The checks that need no daemon and no network.
fn local() -> Result<Vec<Finding>> {
    let places = places()?;
    let mut findings = vec![
        updater(),
        disk(&places),
        copies(&places),
        logins(),
        databases(&places.config),
    ];
    findings.extend(settings(&places));
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    findings.extend(jobs::check());
    Ok(findings)
}

async fn health(daemon: &Daemon<'_>) -> Result<Value> {
    let request = daemon.client.get(format!("{}/health", daemon.base));
    let response = request.timeout(Duration::from_secs(5)).send().await?;
    Ok(response.error_for_status()?.json().await?)
}

fn answers(url: &str, health: &Result<Value>) -> Finding {
    const CHECK: &str = "daemon";
    let health = match health {
        Ok(health) => health,
        Err(error) => {
            return fail(
                CHECK,
                format!("no answer at {url}: {}", error.root_cause()),
                "run `ocean`, which starts it. If it does not start, the file that its \
                 output goes to says why or names the log that does, under launchd \
                 /private/tmp/ocean-daemon.log",
            )
        }
    };
    let problems = health["problems"].as_array().into_iter().flatten();
    let problems: Vec<&str> = problems.filter_map(Value::as_str).collect();
    if problems.is_empty() {
        ok(CHECK, format!("runs at {url}"))
    } else {
        warn(
            CHECK,
            format!("runs at {url} and reports {}", problems.join(", ")),
            format!(
                "docs/OPERATIONS.md explains the codes, and {} has the reason",
                log()
            ),
        )
    }
}

/// The daemon writes a log of its own when its output goes to a file.
fn log() -> String {
    let log = places().map(|places| places.state.join("logs/daemon.log"));
    let log = log.ok().filter(|log| log.is_file());
    log.map_or("its log".to_owned(), |log| log.display().to_string())
}

/// What `main` has more than `revision`. The second page has no list of changed
/// files, which would be long.
async fn compare_with_main(client: &reqwest::Client, revision: &str) -> Result<Value> {
    const REPOSITORY: &str = "https://api.github.com/repos/KINGMAKER-SYSTEMS/ocean";
    let response = client
        .get(format!(
            "{REPOSITORY}/compare/{revision}...main?per_page=1&page=2"
        ))
        .header("User-Agent", "ocean-doctor")
        .timeout(Duration::from_secs(10))
        .send()
        .await?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(json!({ "status": "unknown" }));
    }
    Ok(response.error_for_status()?.json().await?)
}

fn version(program: &str, revision: &str, main: &Result<Value>) -> Finding {
    const CHECK: &str = "version";
    /// `main` changes several times a day, and the updater needs some hours.
    const LATE: TimeDelta = TimeDelta::days(2);
    let program = format!("{program} is {}", revision.get(..9).unwrap_or(revision));
    let main = match main {
        Ok(main) => main,
        Err(error) => {
            return warn(
                CHECK,
                format!("{program}; GitHub did not say how old that is: {error}"),
                "try again with a connection to the internet",
            )
        }
    };
    let behind = main["ahead_by"].as_u64();
    let made = main["base_commit"]["commit"]["committer"]["date"].as_str();
    let made = made.and_then(|made| made.parse::<DateTime<Utc>>().ok());
    match (main["status"].as_str(), behind, made) {
        (Some("identical"), ..) => ok(CHECK, format!("{program}, the newest of main")),
        (Some("ahead"), Some(behind), Some(made)) => {
            let message = format!(
                "{program}, {behind} changes behind main, from {}",
                ago(made)
            );
            if Utc::now() - made < LATE {
                ok(CHECK, message)
            } else {
                warn(
                    CHECK,
                    message,
                    "run `ocean-update`, or the installers in ops/",
                )
            }
        }
        _ => warn(
            CHECK,
            format!("{program}, which is not from main"),
            "run `ocean-update`, or the installers in ops/, unless you built it yourself",
        ),
    }
}

/// `state.json` of `ops/update-ocean-daemon.sh`. The updater of the npm package has
/// none; `jobs` sees whether that one fails.
fn updater() -> Finding {
    const CHECK: &str = "updater";
    const FOLDER: &str = ".local/libexec/ocean-daemon/update";
    let home = std::env::var_os("HOME").unwrap_or_default();
    match fs::read_to_string(Path::new(&home).join(FOLDER).join("state.json")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => ok(
            CHECK,
            "the updater for a daemon built from source is not installed",
        ),
        Err(error) => warn(CHECK, error.to_string(), format!("see ~/{FOLDER}/log")),
        Ok(state) => updater_state(&serde_json::from_str(&state).unwrap_or_default()),
    }
}

fn updater_state(state: &Value) -> Finding {
    const CHECK: &str = "updater";
    const LOG: &str = "see ~/.local/libexec/ocean-daemon/update/log";
    let text = |key: &str| state[key].as_str().unwrap_or("unknown");
    let reason = text("reason");
    let Ok(checked) = text("checked_at").parse::<DateTime<Utc>>() else {
        return warn(CHECK, "its last result cannot be read", LOG);
    };
    let message = format!("{}, {reason}, {}", text("result"), ago(checked));
    if text("result") == "error" {
        fail(CHECK, message, LOG)
    } else if Utc::now() - checked > TimeDelta::days(1) {
        warn(CHECK, message, "see why its job does not run")
    } else if matches!(reason, "checks-failed" | "sha-rejected") {
        warn(CHECK, message, "it waits for the next change on main")
    } else if reason == "disk-low" {
        warn(
            CHECK,
            message,
            "free some disk space: it builds only with 10 GB free",
        )
    } else {
        ok(CHECK, message)
    }
}

fn disk(places: &Places) -> Finding {
    const CHECK: &str = "disk";
    let free = |folder: &Path| {
        let there = folder.ancestors().find(|folder| folder.exists());
        fs2::available_space(there.unwrap_or(folder))
    };
    let least = free(&places.config).and_then(|config| Ok(config.min(free(&places.state)?)));
    match least {
        Ok(free) => space(free),
        Err(error) => warn(CHECK, error.to_string(), "look at the disk"),
    }
}

fn space(free: u64) -> Finding {
    const CHECK: &str = "disk";
    const GB: u64 = 1_000_000_000;
    let message = format!("{:.1} GB free", free as f64 / GB as f64);
    if free < GB {
        fail(CHECK, message, "delete what you do not need, soon")
    } else if free < 5 * GB {
        warn(CHECK, message, "delete what you do not need")
    } else {
        ok(CHECK, message)
    }
}

fn copies(places: &Places) -> Finding {
    const CHECK: &str = "copies";
    if refuse_unfinished_restore(&places.copies).is_err() {
        return fail(
            CHECK,
            "a restore was interrupted, and the daemon does not start",
            "run `ocean restore --use`, which finishes it",
        );
    }
    let number = match finished(&places.copies) {
        Ok(copies) => copies.len(),
        Err(error) => return fail(CHECK, format!("{error:#}"), "look at that folder"),
    };
    let (Some(last), 1..) = (last_check(&places.copies), number) else {
        return fail(
            CHECK,
            "there is none",
            "start the daemon, which makes one within a minute, or run `ocean-daemon --copy-now`",
        );
    };
    let message = format!("{number}, last checked {}", ago(last.time));
    if let [problem, ..] = &last.problems[..] {
        let all = last.problems.len();
        let message = format!("{message}, without {all} items, first {problem}");
        return warn(
            CHECK,
            message,
            format!("see `last-check` in {}", places.copies.display()),
        );
    }
    if Utc::now() - last.time > TimeDelta::hours(1) {
        return warn(CHECK, message, "start the daemon, which makes them");
    }
    ok(CHECK, message)
}

/// Names only.
fn logins() -> Finding {
    const CHECK: &str = "logins";
    let models = ocean_providers::configured_models(&ocean_providers::ProviderEnv::from_process());
    let ready = models.into_iter().filter(|model| model.ready);
    let ready: BTreeSet<String> = ready.map(|model| model.model.provider).collect();
    if ready.is_empty() {
        return warn(
            CHECK,
            "none that this terminal knows of",
            "type /login in `ocean`, unless only the daemon's environment has them",
        );
    }
    ok(CHECK, Vec::from_iter(ready).join(", "))
}

/// What a daemon that starts now would leave out. No finding quotes the file.
fn settings(places: &Places) -> Vec<Finding> {
    const CHECK: &str = "settings";
    let problems = Settings::at_next_start(&places.config, &places.state).problems;
    if problems.is_empty() {
        return vec![ok(CHECK, "ocean.toml is correct or not there")];
    }
    let file = places.config.join("ocean.toml");
    problems
        .iter()
        .map(|problem| {
            let fix = if problem.is_about_tool_servers() {
                format!("correct {}; the next turn reads it", file.display())
            } else {
                format!("correct {} and restart the daemon", file.display())
            };
            if problem.refuses_turns {
                fail(CHECK, format!("{problem}; no turn starts"), fix)
            } else if problem.section == "ocean.toml" {
                fail(CHECK, problem.to_string(), fix)
            } else {
                warn(CHECK, problem.to_string(), fix)
            }
        })
        .collect()
}

fn databases(config: &Path) -> Finding {
    const CHECK: &str = "databases";
    let databases = [
        (places::rooms_database(config), ocean_store::SCHEMA_VERSION),
        (
            config.join("memory.sqlite"),
            ocean_agent::MEMORY_SCHEMA_VERSION,
        ),
        (
            places::titles_database(config),
            ocean_longhouse::escrow::SCHEMA_VERSION,
        ),
        (
            config.join("observatory.db"),
            ocean_observatory::STORE_SCHEMA_VERSION.into(),
        ),
    ];
    let mut versions = Vec::new();
    let mut unfinished = Vec::new();
    for (path, supported) in databases {
        if !path.exists() {
            continue;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        match ocean_store::database_version(&path) {
            Ok(version) if version > supported => {
                return fail(
                    CHECK,
                    format!("{name} is from a newer Ocean (version {version}, this one reads up to {supported})"),
                    "update Ocean, or put back a copy from before the update",
                )
            }
            Ok(version) => versions.push(format!("{name} {version}")),
            Err(error) if to_roll_back(&error) => unfinished.push(name.into_owned()),
            Err(error) => {
                return fail(
                    CHECK,
                    format!("{name} cannot be read: {error}"),
                    "put back a copy with `ocean restore`",
                )
            }
        }
    }
    if !unfinished.is_empty() {
        return warn(
            CHECK,
            format!("a crash interrupted a change of {}", unfinished.join(", ")),
            "start the daemon, which repairs it",
        );
    }
    if versions.is_empty() {
        return ok(CHECK, "there is none yet");
    }
    ok(CHECK, format!("versions: {}", versions.join(", ")))
}

/// True when the first program that may write to the database repairs it.
fn to_roll_back(error: &rusqlite::Error) -> bool {
    let code = error.sqlite_error().map(|error| error.extended_code);
    code == Some(rusqlite::ffi::SQLITE_READONLY_ROLLBACK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finding_is_one_line() {
        let finding = fail("disk", "0.5 GB free", "delete something");
        let expected = "fail  disk       0.5 GB free. Fix: delete something";
        assert_eq!(line(&finding), expected);
        assert_eq!(line(&ok("disk", "9 GB free")), "ok    disk       9 GB free");
    }

    #[test]
    fn a_build_is_late_when_main_moved_on_for_days() {
        let revision = "0123456789abcdef";
        let compared = |days| {
            let made = Utc::now() - TimeDelta::days(days);
            let commit = json!({ "commit": { "committer": { "date": made } } });
            json!({ "status": "ahead", "ahead_by": 12, "base_commit": commit })
        };
        let today = version("ocean", revision, &Ok(compared(0)));
        assert_eq!(today.status, Status::Ok);
        let late = version("ocean", revision, &Ok(compared(9)));
        assert_eq!(late.status, Status::Warn);
        let expected = "ocean is 012345678, 12 changes behind main, from 9 days ago";
        assert_eq!(late.message, expected);

        let same = json!({ "status": "identical", "ahead_by": 0 });
        assert_eq!(version("ocean", revision, &Ok(same)).status, Status::Ok);
        for other in ["diverged", "behind", "unknown"] {
            let other = version("ocean", revision, &Ok(json!({ "status": other })));
            assert!(other.message.ends_with("not from main"), "{other:?}");
        }
        let offline = version("ocean", revision, &Err(anyhow::anyhow!("no route")));
        assert_eq!(offline.status, Status::Warn);
    }

    #[test]
    fn the_updater_fails_waits_or_stands_still() {
        let state = |result: &str, reason: &str, hours| {
            let checked = Utc::now() - TimeDelta::hours(hours);
            updater_state(&json!({ "result": result, "reason": reason, "checked_at": checked }))
        };
        assert_eq!(
            state("current", "main-equals-installed", 1).status,
            Status::Ok
        );
        assert_eq!(state("skip", "checks-pending", 1).status, Status::Ok);
        assert_eq!(state("skip", "sha-rejected", 1).status, Status::Warn);
        let full = state("skip", "disk-low", 1);
        assert_eq!(full.status, Status::Warn);
        assert!(full.fix.unwrap().contains("10 GB"));
        assert_eq!(
            state("current", "main-equals-installed", 30).status,
            Status::Warn
        );
        let failed = state("error", "build-failed", 3);
        assert_eq!(failed.status, Status::Fail);
        assert_eq!(failed.message, "error, build-failed, 3 hours ago");
        assert_eq!(updater_state(&Value::Null).status, Status::Warn);
    }

    #[test]
    fn a_full_disk_is_seen_in_time() {
        assert_eq!(space(900_000_000).status, Status::Fail);
        assert_eq!(space(4_900_000_000).status, Status::Warn);
        assert_eq!(space(5_100_000_000), ok("disk", "5.1 GB free"));
    }
}
