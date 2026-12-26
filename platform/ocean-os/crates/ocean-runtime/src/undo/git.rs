//! Runs Git without running anything a project brings along.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use ocean_spawn::{command, folder::look_in_time, stay_if_the_process_ends, Group, Purpose};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use super::UndoError;

/// The most output of one command that is read. A folder whose listing is
/// longer has too many files to record.
const OUTPUT_LIMIT: u64 = 64 * 1024 * 1024;
const TIME_LIMIT: Duration = Duration::from_secs(5 * 60);

/// The Git program, and the home where it finds the user's settings.
#[derive(Debug, Clone)]
pub(super) struct Program {
    pub(super) path: OsString,
    pub(super) home: PathBuf,
}

pub(super) struct Git {
    folder: PathBuf,
    command: Command,
    input: Vec<u8>,
    time_limit: Duration,
}

pub(super) struct Output {
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: String,
}

impl Git {
    fn new(program: &Program, folder: &Path) -> Self {
        let mut command = Command::from(command(&program.path, Purpose::Record));
        // Variables such as `GIT_DIR` would point Git somewhere else.
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().to_uppercase().starts_with("GIT_") {
                command.env_remove(name);
            }
        }
        command.env("HOME", &program.home).env("LC_ALL", "C");
        command.arg("-C").arg(folder);
        let git = Self {
            folder: folder.to_owned(),
            command,
            input: Vec::new(),
            time_limit: TIME_LIMIT,
        };
        git.setting("core.hooksPath=/dev/null")
            .setting("core.fsmonitor=false")
    }

    /// Git reading the project in `folder`, with the project's and the user's
    /// settings.
    pub(super) fn project(program: &Program, folder: &Path) -> Self {
        Self::new(program, folder)
            // The project's staging area is not refreshed on disk.
            .env("GIT_OPTIONAL_LOCKS", "0")
            // A partial clone does not fetch what it lacks.
            .env("GIT_NO_LAZY_FETCH", "1")
    }

    /// Git working on Ocean's own data, with no settings but the ones here.
    pub(super) fn own(program: &Program, folder: &Path) -> Self {
        Self::new(program, folder)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Ocean")
            .env("GIT_AUTHOR_EMAIL", "ocean@localhost")
            .env("GIT_COMMITTER_NAME", "Ocean")
            .env("GIT_COMMITTER_EMAIL", "ocean@localhost")
            .setting("gc.auto=0")
            // A power failure must not leave damaged copies behind.
            .setting("core.fsync=loose-object")
            .setting("core.fsyncMethod=batch")
    }

    pub(super) fn setting(self, setting: &str) -> Self {
        self.args(["-c", setting])
    }

    pub(super) fn env(mut self, name: &str, value: impl AsRef<OsStr>) -> Self {
        self.command.env(name, value);
        self
    }

    pub(super) fn args<S: AsRef<OsStr>>(mut self, args: impl IntoIterator<Item = S>) -> Self {
        self.command.args(args);
        self
    }

    /// Paths for a command that reads them from its input, each ended by NUL.
    pub(super) fn paths(self, paths: &[String]) -> Self {
        self.input(paths.join("\0") + "\0")
    }

    pub(super) fn input(mut self, input: impl Into<Vec<u8>>) -> Self {
        self.input = input.into();
        self
    }

    pub(super) fn time_limit(mut self, limit: Duration) -> Self {
        self.time_limit = limit;
        self
    }

    /// The first line that the command prints.
    pub(super) async fn line(self) -> Result<String, UndoError> {
        let output = self.run().await?;
        let text = String::from_utf8_lossy(&output.stdout);
        Ok(text.lines().next().unwrap_or_default().to_string())
    }

    pub(super) async fn run(self) -> Result<Output, UndoError> {
        let result = self.run_to_the_end().await;
        // A daemon that is ending kills its Git, and no turn may take the next step
        // after that.
        stay_if_the_process_ends().await;
        result
    }

    async fn run_to_the_end(mut self) -> Result<Output, UndoError> {
        look_in_time(&self.folder)
            .await
            .map_err(|silent| UndoError::Failed(silent.to_string()))?;
        self.command.stdin(Stdio::piped());
        self.command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let (mut child, mut group) =
            Group::start(&mut self.command).map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound => UndoError::NoGit,
                _ => UndoError::from(error),
            })?;
        let (mut stdin, stdout, stderr) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let input = self.input;
        let work = async {
            let write = async {
                if let Some(mut stdin) = stdin.take() {
                    // A command that stops reading early says why when it exits.
                    let _ = stdin.write_all(&input).await;
                }
                Ok(())
            };
            let (stdout, stderr, ()) = tokio::try_join!(read(stdout), read(stderr), write)?;
            Ok::<_, UndoError>((stdout, stderr, child.wait().await?))
        };
        let (stdout, stderr, status) = tokio::time::timeout(self.time_limit, work)
            .await
            .map_err(|_| UndoError::Failed("Git took too long".into()))??;
        group.disarm();
        let stderr = String::from_utf8_lossy(&stderr).into_owned();
        if status.success() {
            return Ok(Output { stdout, stderr });
        }
        let reason = stderr.lines().find(|line| !line.is_empty());
        Err(UndoError::Failed(match reason {
            Some(line) => format!("Git: {}", line.trim_start_matches("fatal: ")),
            None => format!("Git ended with {status}"),
        }))
    }
}

async fn read(pipe: Option<impl AsyncRead + Unpin>) -> Result<Vec<u8>, UndoError> {
    let mut bytes = Vec::new();
    if let Some(pipe) = pipe {
        pipe.take(OUTPUT_LIMIT + 1).read_to_end(&mut bytes).await?;
    }
    if bytes.len() as u64 > OUTPUT_LIMIT {
        return Err(UndoError::TooManyFiles);
    }
    Ok(bytes)
}
