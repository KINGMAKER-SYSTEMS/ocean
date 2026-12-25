//! Runs Git for questions that change nothing.

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use ocean_spawn::{command, Group, Purpose};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

const TIME_LIMIT: Duration = Duration::from_secs(60);
const OUTPUT_LIMIT: u64 = 64 * 1024 * 1024;
/// How many commits say what usually changes together.
const COMMITS: &str = "200";

/// What Git prints for `args` in `folder`. An error never quotes Git, whose words
/// hold paths.
pub(crate) fn git(folder: &Path, args: &[&str], input: String) -> Result<Vec<u8>> {
    match run(folder, args, input, TIME_LIMIT)? {
        Some((0, output)) => Ok(output),
        Some((code, _)) => bail!("git {} ended with {code}", args[0]),
        None => bail!("git {} took too long", args[0]),
    }
}

/// What Git prints for a search, or `None` when it does not end before `until`.
/// `may_end_with` is the exit code that says that nothing was found.
fn search(
    folder: &Path,
    args: &[&str],
    may_end_with: i32,
    until: Instant,
) -> Result<Option<Vec<u8>>> {
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Ok(None);
    }
    let Some((code, output)) = run(folder, args, String::new(), left)? else {
        return Ok(None);
    };
    ensure!(
        code == 0 || code == may_end_with,
        "git {} ended with {code}",
        args[0]
    );
    Ok(Some(output))
}

/// The lines that hold one of `words`, each as path, line number and word. They
/// are searched in the folder, or in a commit. `None` when `until` came first.
pub(crate) fn grep(
    folder: &Path,
    commit: Option<&str>,
    words: &[&str],
    until: Instant,
) -> Result<Option<Vec<(String, usize)>>> {
    let mut args = vec!["grep", "-IzonwF", "--no-color", "--full-name"];
    args.extend(words.iter().flat_map(|word| ["-e", word]));
    args.extend(commit);
    args.push("--");
    let Some(output) = search(folder, &args, 1, until)? else {
        return Ok(None);
    };
    let prefix = commit.map(|commit| format!("{commit}:"));
    let found = String::from_utf8_lossy(&output);
    let hit = |line: &str| {
        let mut parts = line.split('\0');
        let path = parts.next()?;
        let path = path.strip_prefix(prefix.as_deref().unwrap_or_default())?;
        Some((path.to_string(), parts.next()?.parse().ok()?))
    };
    Ok(Some(found.lines().filter_map(hit).collect()))
}

/// The files that each of the last commits changed that changed one of `paths`.
/// `None` when `until` came first.
pub(crate) fn changed_together(
    folder: &Path,
    commit: Option<&str>,
    paths: &[&str],
    until: Instant,
) -> Result<Option<Vec<Vec<String>>>> {
    let mut args = vec![
        "log",
        "-n",
        COMMITS,
        "--full-diff",
        "--no-merges",
        "--no-renames",
        "--name-only",
        "-z",
        "--format=%x01",
        commit.unwrap_or("HEAD"),
        "--",
    ];
    args.extend(paths);
    // Git ends with 128 in a repository without a commit, which has no history.
    let Some(output) = search(folder, &args, 128, until)? else {
        return Ok(None);
    };
    let commits = output.split(|byte| *byte == 1).map(|commit| {
        let paths = texts(commit).map(|path| path.trim_start_matches('\n'));
        let paths = paths.filter(|path| !path.is_empty());
        paths.map(str::to_string).collect()
    });
    Ok(Some(commits.collect()))
}

/// Texts that each end with NUL, without those that are not UTF-8.
pub(crate) fn texts(output: &[u8]) -> impl Iterator<Item = &str> {
    let parts = output.split(|byte| *byte == 0);
    parts.filter_map(|part| {
        std::str::from_utf8(part)
            .ok()
            .filter(|text| !text.is_empty())
    })
}

/// The exit code and the output, or `None` when Git was stopped after `limit`.
fn run(
    folder: &Path,
    args: &[&str],
    input: String,
    limit: Duration,
) -> Result<Option<(i32, Vec<u8>)>> {
    let mut command = Command::from(command("git", Purpose::Probe));
    // Variables such as `GIT_DIR` would point Git somewhere else.
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().to_uppercase().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    command
        .arg("-C")
        .arg(folder)
        // The project's settings start no file monitor and no signature program. A clean
        // filter they can, as in every `git status`.
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "log.showSignature=false",
        ])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        // `app/[id]/page.tsx` is one file.
        .env("GIT_LITERAL_PATHSPECS", "1")
        // A partial clone does not fetch what it lacks.
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let (mut child, mut group) = Group::start(&mut command).context("Git did not start")?;
        let mut stdin = child.stdin.take().context("Git has no input")?;
        let stdout = child.stdout.take().context("Git has no output")?;
        let work = async {
            let write = async {
                // A command that stops reading early says why when it exits.
                let _ = stdin.write_all(input.as_bytes()).await;
                drop(stdin);
            };
            let mut output = Vec::new();
            let mut limited = stdout.take(OUTPUT_LIMIT + 1);
            let (read, ()) = tokio::join!(limited.read_to_end(&mut output), write);
            read?;
            ensure!(output.len() as u64 <= OUTPUT_LIMIT, "Git printed too much");
            let code = child.wait().await?.code().unwrap_or(-1);
            Ok((code, output))
        };
        let Ok(result) = tokio::time::timeout(limit, work).await else {
            return Ok(None);
        };
        if result.is_ok() {
            group.disarm();
        }
        result.map(Some)
    })
}
