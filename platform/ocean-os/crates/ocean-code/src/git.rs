//! Runs Git for questions that change nothing.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use ocean_spawn::{command, Group, Purpose};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

const TIME_LIMIT: Duration = Duration::from_secs(60);
const OUTPUT_LIMIT: u64 = 64 * 1024 * 1024;

/// What Git prints for `args` in `folder`. An error never quotes Git, whose words
/// hold paths.
pub(crate) fn git(folder: &Path, args: &[&str], input: String) -> Result<Vec<u8>> {
    match run(folder, args, input)? {
        (0, output) => Ok(output),
        (code, _) => bail!("git {} ended with {code}", args[0]),
    }
}

/// The lines that hold one of `words`, each as path, line number and word. They
/// are searched in the folder, or in a commit.
pub(crate) fn grep(
    folder: &Path,
    commit: Option<&str>,
    words: &[&str],
) -> Result<Vec<(String, usize)>> {
    let mut args = vec!["grep", "-IzonwF", "--no-color", "--full-name"];
    args.extend(words.iter().flat_map(|word| ["-e", word]));
    args.extend(commit);
    args.push("--");
    // 1 says that nothing was found.
    let (code, output) = run(folder, &args, String::new())?;
    ensure!(code <= 1, "git grep ended with {code}");
    let prefix = commit.map(|commit| format!("{commit}:"));
    let found = String::from_utf8_lossy(&output);
    let hit = |line: &str| {
        let mut parts = line.split('\0');
        let path = parts.next()?;
        let path = path.strip_prefix(prefix.as_deref().unwrap_or_default())?;
        Some((path.to_string(), parts.next()?.parse().ok()?))
    };
    Ok(found.lines().filter_map(hit).collect())
}

fn run(folder: &Path, args: &[&str], input: String) -> Result<(i32, Vec<u8>)> {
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
        // The project's own settings must not start a program.
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "log.showSignature=false",
        ])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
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
        let result = tokio::time::timeout(TIME_LIMIT, work)
            .await
            .context("Git took too long")?;
        if result.is_ok() {
            group.disarm();
        }
        result
    })
}
