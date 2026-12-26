use std::ffi::OsStr;
use std::fs::File;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use futures::future::maybe_done;
use ocean_spawn::{
    command, folder::start_in, stay_if_the_process_ends, walls::may_write, Group, Purpose,
};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{ChildStderr, ChildStdout, Command};
use tokio::task::unconstrained;
use tokio::time::{sleep, timeout, Duration};

use crate::artifacts::{SharedArtifacts, MAX_DURABLE_ENTRY_BYTES};
use crate::jobs::{folder::STAGES, Job, JobHost, Wait, What, LONGEST};
use crate::output_meta::OutputMeta;
use crate::progress::ToolProgress;
use crate::tools::delete_guard::{self, DeleteGuard, Launch};
use crate::tools::wait_for::LONGEST_CALL;
use crate::types::{AgentTool, AgentToolResult, Concurrency, ToolExecutionResult};

mod job;
mod login_path;
mod printed;
mod readers;
mod script;
mod sleeps;

use sleeps::Sleep;

/// Retention bound for unbound commands and the separately capped login-PATH
/// probes. Artifact-enabled executions instead use the durable entry quota.
const MAX_CAPTURE_BYTES: usize = 2 * 1024 * 1024;

/// How much of a long stream a result shows. Of a text that is the first and the
/// last part, because the end usually says how it went.
pub(crate) const SHOWN_BYTES: usize = 10_000;
pub(crate) const SHOWN_HEAD_BYTES: usize = 3_000;
pub(crate) const SHOWN_TAIL_BYTES: usize = SHOWN_BYTES - SHOWN_HEAD_BYTES;

/// The time limit of a call that names none. Some models fill it in, so a call
/// with exactly this one counts as a call without.
const DEFAULT_TIMEOUT_MS: u64 = 120_000;

/// How the error of a command that reached its time limit starts.
pub(crate) const TIMED_OUT: &str = "command timed out after";

/// How long the last output of a stopped command may take to be read.
pub(crate) const KILL_LIMIT: Duration = Duration::from_millis(200);

/// How long the output of a command may stay open after the command itself has
/// ended. What has it open after that is a background process.
pub(crate) const BACKGROUND_AFTER: Duration = Duration::from_secs(1);

/// The log of a background process starts over when it is longer than this.
const LOG_BYTES: u64 = 8 * 1024 * 1024;

/// How the note on a background process starts, after the exit code.
pub(crate) const BACKGROUND: &str = "; a background process";

pub struct BashTool {
    cwd: Option<PathBuf>,
    /// Minimizer M2 additive argv mode. Off by default: the tool then offers
    /// exactly the legacy `command`-only schema and argument handling. The
    /// built-in provider enables it only for turns whose `SessionContext`
    /// carries the (default-off) command-output-minimization gate.
    argv_mode: bool,
    artifacts: Option<SharedArtifacts>,
    /// Named in the delete guard's record.
    session: Option<String>,
    /// Used instead of the guard installed for the whole process.
    guard: Option<Arc<DeleteGuard>>,
    /// Set when commands can outlive their call.
    jobs: Option<Arc<dyn JobHost>>,
}

/// Description offered when argv mode is enabled.
const ARGV_MODE_DESCRIPTION: &str =
    "Run a command. Provide exactly one of `command` (shell source run via \
`bash -lc <cmd>`) or `argv` (a program and its arguments executed directly, \
with no shell). Returns combined stdout/stderr and exit code.";

/// The provider-portable plain-object schema offered in argv mode: optional
/// `command`, optional string-array `argv`, optional `timeout_ms`, no
/// `oneOf`/`anyOf`/`required`. The XOR contract is stated in the descriptions
/// and enforced at runtime before spawn.
pub fn argv_mode_parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "command": {
                "type": "string",
                "description": "Shell source run via `bash -lc`. Provide exactly one of `command` or `argv`; omit the other or leave it empty."
            },
            "argv": {
                "type": "array",
                "items": {"type": "string"},
                "description": "Program and arguments executed directly without a shell: no aliases, functions, expansion, redirection, or pipes. Provide exactly one of `command` or `argv`; omit the other or leave it empty."
            },
            "timeout_ms": {
                "type": "integer",
                "default": 120000,
                "description": "The command is killed when it takes longer than this. Give long work, such as a build, more."
            }
        }
    })
}

/// The schema of a tool with jobs: `parameters` with what a job changes.
fn with_job_parameters(mut parameters: Value) -> Value {
    let properties = &mut parameters["properties"];
    properties["timeout_ms"] = json!({
        "type": "integer",
        "description": "The command is killed when it takes longer than this. Give it only when you need the result in this call. Without it, a command that still runs after two minutes goes on in the background as a job, and its result comes to you later."
    });
    properties["background"] = json!({
        "type": "boolean",
        "default": false,
        "description": "Return at once and let the command run as a job, for example a server."
    });
    parameters
}

/// Which execution mode a validated argv-mode call selected.
enum Invocation<'a> {
    Command(&'a str),
    Argv(Vec<&'a str>),
}

impl Invocation<'_> {
    fn only_reads(&self) -> bool {
        match self {
            Self::Command(command) => readers::script_only_reads(command),
            Self::Argv(argv) => readers::argv_only_reads(argv),
        }
    }
}

fn in_background(args: &Value) -> bool {
    args.get("background").and_then(Value::as_bool) == Some(true)
}

/// Validate the argv-mode XOR contract before anything is spawned.
fn parse_argv_mode_args(args: &Value) -> Result<Invocation<'_>, String> {
    // Models that fill in every schema property (the Codex family) send the
    // unused field as an empty placeholder: `"command": ""` beside a real
    // `argv`, or `"argv": []` beside a real `command`. An empty value selects
    // nothing, so it counts as absent, exactly like `null`.
    let command = args
        .get("command")
        .filter(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty()));
    let argv = args
        .get("argv")
        .filter(|v| !v.is_null() && v.as_array().is_none_or(|items| !items.is_empty()));
    match (command, argv) {
        (Some(_), Some(_)) => Err("provide exactly one of 'command' or 'argv', not both".into()),
        (None, None) => Err("provide exactly one of 'command' or 'argv'".into()),
        (Some(command), None) => command
            .as_str()
            .map(Invocation::Command)
            .ok_or_else(|| "'command' must be a string".into()),
        (None, Some(argv)) => {
            let items = argv
                .as_array()
                .ok_or("'argv' must be an array of strings")?;
            let tokens = items
                .iter()
                .map(|item| item.as_str().ok_or("'argv' must be an array of strings"))
                .collect::<Result<Vec<_>, _>>()?;
            match tokens.first() {
                None => Err("'argv' must not be empty".into()),
                Some(&"") => Err("'argv' executable must not be empty".into()),
                Some(_) => Ok(Invocation::Argv(tokens)),
            }
        }
    }
}

/// Strictly and conservatively tokenize a simple single-command `command`
/// string solely for `ocean-minimizer` classification.
///
/// Fails closed (returns `None`) if `command` contains any shell
/// metacharacter, operator, expansion, compound syntax, control character,
/// unclosed quote, empty command, or leading `VAR=val` environment assignment.
/// Never alters how `BashTool` executes the command.
pub(crate) fn tokenize_simple_command(command: &str) -> Option<Vec<String>> {
    if command.chars().any(is_disallowed_shell_char) {
        return None;
    }

    let [words] = &script::commands(command)?[..] else {
        return None;
    };
    let tokens: Vec<String> = words.iter().map(|word| word.text.clone()).collect();
    let first = tokens.first()?;
    if first.is_empty() || first.contains('=') {
        return None;
    }
    Some(tokens)
}

fn is_disallowed_shell_char(ch: char) -> bool {
    matches!(
        ch,
        '|' | '&'
            | ';'
            | '>'
            | '<'
            | '$'
            | '`'
            | '('
            | ')'
            | '\n'
            | '\r'
            | '*'
            | '?'
            | '['
            | ']'
            | '~'
            | '{'
            | '}'
            | '\\'
            | '#'
    ) || (ch.is_ascii_control() && ch != '\t')
}

/// The already-validated direct `argv` of an argv-mode call, or the
/// conservatively tokenized single command when the call used a simple
/// `command` string. Used solely by the output-economy wrapper to derive M1
/// invocation identity; returns `None` for every other shape and never alters
/// how `BashTool` executes the command.
pub(crate) fn minimizer_argv(args: &Value) -> Option<Vec<String>> {
    match parse_argv_mode_args(args).ok()? {
        Invocation::Argv(tokens) => Some(tokens.into_iter().map(str::to_owned).collect()),
        Invocation::Command(cmd) => tokenize_simple_command(cmd),
    }
}

/// Whether an argv-mode call only shows what is already there.
pub(crate) fn only_reads(args: &Value) -> bool {
    parse_argv_mode_args(args).is_ok_and(|invocation| invocation.only_reads())
}

/// Whether `render` made this of an output that was too long to show whole. A saved
/// chat has only the text of a result to tell.
pub(crate) fn is_cut(text: &str) -> bool {
    text.starts_with("[stdout]\n") && text.contains("\n[stderr: bytes 0..")
}

/// The file that a call prints, if it prints one and does nothing else.
pub(crate) fn printed_file(args: &Value, cwd: &std::path::Path) -> Option<PathBuf> {
    let commands = match parse_argv_mode_args(args).ok()? {
        Invocation::Command(command) => script::commands(command)?,
        Invocation::Argv(argv) => vec![argv.into_iter().map(script::Word::literal).collect()],
    };
    printed::file(&commands, cwd)
}

impl Default for BashTool {
    fn default() -> Self {
        Self::new()
    }
}

impl BashTool {
    pub fn new() -> Self {
        Self {
            cwd: None,
            argv_mode: false,
            artifacts: None,
            session: None,
            guard: None,
            jobs: None,
        }
    }

    pub fn for_cwd(cwd: PathBuf) -> Self {
        Self {
            cwd: Some(cwd),
            ..Self::new()
        }
    }

    pub(crate) fn with_artifacts(mut self, artifacts: SharedArtifacts) -> Self {
        self.artifacts = Some(artifacts);
        self
    }

    #[must_use]
    pub fn with_session(mut self, session: String) -> Self {
        self.session = Some(session);
        self
    }

    /// Use this delete guard rather than the installed one.
    #[must_use]
    pub fn with_guard(mut self, guard: Arc<DeleteGuard>) -> Self {
        self.guard = Some(guard);
        self
    }

    /// Run every command as a job of `host`, so that it can go on after its call.
    #[must_use]
    pub fn with_jobs(mut self, host: Arc<dyn JobHost>) -> Self {
        self.jobs = Some(host);
        self
    }

    fn guard(&self) -> Option<Arc<DeleteGuard>> {
        self.guard.clone().or_else(delete_guard::installed)
    }

    /// Enable the additive, explicitly tokenized `argv` mode (minimizer M2).
    #[must_use]
    pub fn with_argv_mode(mut self) -> Self {
        self.argv_mode = true;
        self
    }

    /// Whether the additive `argv` mode is enabled for this instance.
    pub fn argv_mode(&self) -> bool {
        self.argv_mode
    }

    fn invocation<'a>(&self, args: &'a Value) -> Result<Invocation<'a>, String> {
        if self.argv_mode {
            return parse_argv_mode_args(args);
        }
        let command = args.get("command").and_then(Value::as_str);
        Ok(Invocation::Command(command.ok_or("missing 'command'")?))
    }
}

/// What a stream gave until its end, or until the command was over. Counting
/// continues after the retention quota has been exhausted.
#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
    total: usize,
    /// Whether reading ended with an error.
    failed: bool,
}

impl Capture {
    fn complete(&self) -> bool {
        !self.failed && self.bytes.len() == self.total
    }

    /// The whole stream, if it is complete and can be shown as text.
    fn text(&self) -> Option<&str> {
        self.text_so_far().filter(|text| text.len() == self.total)
    }

    /// The same, but without a last character that is not complete. A program
    /// that writes in blocks can be stopped in the middle of one.
    fn text_so_far(&self) -> Option<&str> {
        let bytes = Some(&self.bytes).filter(|bytes| self.complete() && !bytes.contains(&0))?;
        let end = match std::str::from_utf8(bytes) {
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            _ => bytes.len(),
        };
        std::str::from_utf8(&bytes[..end]).ok()
    }
}

fn lock(capture: &Mutex<Capture>) -> MutexGuard<'_, Capture> {
    capture.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn read_capped(stream: impl AsyncRead + Unpin, cap: usize) -> Capture {
    let capture = Mutex::default();
    drain(stream, cap, &capture, ToolProgress::default()).await;
    capture.into_inner().unwrap_or_else(PoisonError::into_inner)
}

/// Read `stream` to its end, and report it to `progress`. What it gave so far is
/// in `capture` even when this future is dropped first.
async fn drain(
    mut stream: impl AsyncRead + Unpin,
    cap: usize,
    capture: &Mutex<Capture>,
    mut progress: ToolProgress,
) {
    let mut buf = [0u8; 8192];
    loop {
        let read = stream.read(&mut buf).await;
        let mut capture = lock(capture);
        match read {
            Ok(0) => break,
            Err(_) => {
                capture.failed = true;
                break;
            }
            Ok(n) => {
                capture.total = capture.total.saturating_add(n);
                let take = n.min(cap - capture.bytes.len());
                capture.bytes.extend_from_slice(&buf[..take]);
                progress.output(&buf[..n]);
            }
        }
    }
}

/// Wait until a command has had its time: `limit`, or `BACKGROUND_AFTER` from the
/// end of its leader. Returns whether the leader has ended.
async fn out_of_time(group: &Group, limit: Duration) -> bool {
    let end = async {
        while !group.leader_has_ended() {
            sleep(Duration::from_millis(100)).await;
        }
    };
    let ended = timeout(limit, end).await.is_ok() || group.leader_has_ended();
    if ended {
        sleep(BACKGROUND_AFTER).await;
    }
    ended
}

/// Go on reading what a background process prints, because it would stop at a
/// full pipe and could end at a closed one. Saves that in a log file, after what
/// was `printed` already, and returns the path of the file.
fn read_in_background(
    stdout: ChildStdout,
    stderr: ChildStderr,
    printed: [&Capture; 2],
) -> std::io::Result<PathBuf> {
    let mut log = tempfile::Builder::new();
    log.prefix("ocean-bash-").suffix(".log").append(true);
    let (log, path) = log.tempfile()?.keep()?;
    for capture in printed {
        append(&log, &capture.bytes);
        let missing = capture.total - capture.bytes.len();
        if missing > 0 {
            let note = format!("\n[... {missing} bytes not kept ...]\n");
            append(&log, note.as_bytes());
        }
    }
    tokio::spawn(async move {
        tokio::join!(save(stdout, &log), save(stderr, &log));
        let end = "\n[background process ended, or closed its output]\n";
        append(&log, end.as_bytes());
    });
    Ok(path)
}

async fn save(mut stream: impl AsyncRead + Unpin, log: &File) {
    let mut buf = [0u8; 8192];
    while let Ok(n @ 1..) = stream.read(&mut buf).await {
        append(log, &buf[..n]);
    }
}

/// Add `text` to a log. When the log is too long, it starts over, because its end
/// says more than its beginning. Nobody is left who could be told of an error.
fn append(mut log: &File, text: &[u8]) {
    if log.metadata().is_ok_and(|file| file.len() > LOG_BYTES) && log.set_len(0).is_ok() {
        let _ = log.write_all(b"[earlier output was removed]\n");
    }
    let _ = log.write_all(text);
}

/// Where to cut a text of more than `SHOWN_BYTES`: the end of its first part
/// and the start of its last part. Cuts at a line break, unless that would hide
/// more than half of a part because its lines are long.
fn head_and_tail(text: &str) -> (usize, usize) {
    let after_line_break = |at: &usize| text.as_bytes()[at - 1] == b'\n';
    let boundary = |at: &usize| text.is_char_boundary(*at);
    let start = text.len() - SHOWN_TAIL_BYTES;
    let head = (SHOWN_HEAD_BYTES / 2..=SHOWN_HEAD_BYTES)
        .rev()
        .find(after_line_break)
        .or_else(|| (0..=SHOWN_HEAD_BYTES).rev().find(boundary));
    let tail = (start..=start + SHOWN_TAIL_BYTES / 2)
        .find(after_line_break)
        .or_else(|| (start..=text.len()).find(boundary));
    (head.unwrap_or(0), tail.unwrap_or(text.len()))
}

#[async_trait]
impl AgentTool for BashTool {
    fn places(&self, _args: &Value) -> Vec<PathBuf> {
        self.cwd.iter().cloned().collect()
    }
    fn execute_timeout(&self, args: &Value) -> std::time::Duration {
        // The first call can wait for the delete guard's self-test.
        let guard_wait = if self.guard().is_some() { 35 } else { 0 };
        let limit = args
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_TIMEOUT_MS);
        let limit = match self.long_sleep(args) {
            Some(_) => LONGEST_CALL,
            None => Duration::from_millis(limit),
        };
        limit.saturating_add(Duration::from_secs(30 + guard_wait))
    }

    fn name(&self) -> &str {
        "bash"
    }
    fn requires_permission(&self) -> bool {
        true
    }
    fn concurrency_for(&self, args: &Value) -> Concurrency {
        match self.invocation(args) {
            Ok(invocation) if invocation.only_reads() => Concurrency::Shared,
            _ => Concurrency::Exclusive,
        }
    }
    fn description(&self) -> &str {
        if self.argv_mode {
            ARGV_MODE_DESCRIPTION
        } else {
            "Run a shell command via `bash -lc <cmd>`. Returns combined stdout/stderr and exit code."
        }
    }
    fn parameters(&self) -> Value {
        let parameters = if self.argv_mode {
            argv_mode_parameters()
        } else {
            json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                    "timeout_ms": {"type": "integer", "default": DEFAULT_TIMEOUT_MS}
                },
                "required": ["command"]
            })
        };
        match self.jobs {
            Some(_) => with_job_parameters(parameters),
            None => parameters,
        }
    }
    async fn execute(&self, id: &str, args: Value) -> Result<AgentToolResult, String> {
        self.execute_reporting(id, args, ToolProgress::default())
            .await
            .map(ToolExecutionResult::into_result)
    }
    async fn execute_reporting(
        &self,
        id: &str,
        args: Value,
        progress: ToolProgress,
    ) -> Result<ToolExecutionResult, String> {
        let result = self.run_guarded(id, &args, progress).await;
        stay_if_the_process_ends().await;
        result.map(ToolExecutionResult::plain)
    }
}

impl BashTool {
    async fn run_guarded(
        &self,
        id: &str,
        args: &Value,
        progress: ToolProgress,
    ) -> Result<AgentToolResult, String> {
        let launch = match self.guard() {
            Some(guard) => {
                guard
                    .begin(self.cwd.as_deref(), self.session.as_deref(), id)
                    .await?
            }
            None => None,
        };
        let result = self.run(launch.as_ref(), id, args, progress).await;
        match launch {
            Some(launch) => launch.finish(result),
            None => result,
        }
    }

    /// The sleep that a command begins with, if that alone would send it to the
    /// background. A call with a time limit wants its result, and one that asks for the
    /// background gets it anyway.
    fn long_sleep(&self, args: &Value) -> Option<Sleep> {
        self.jobs.as_ref()?;
        let limit = args.get("timeout_ms").and_then(Value::as_u64);
        if limit.is_some_and(|limit| limit != DEFAULT_TIMEOUT_MS) || in_background(args) {
            return None;
        }
        let sleep = match self.invocation(args).ok()? {
            Invocation::Command(command) => Sleep::of(command),
            Invocation::Argv(tokens) => Sleep::of(&shell_words::join(tokens)),
        };
        sleep.filter(|sleep| sleep.time > Duration::from_millis(DEFAULT_TIMEOUT_MS))
    }

    /// Wait without a process, if the command does nothing but sleep.
    async fn only_wait(&self, id: &str, sleep: &Sleep) -> Option<AgentToolResult> {
        let host = self.jobs.as_ref()?;
        if !sleep.is_all || !host.waits().contains(&What::Time) {
            return None;
        }
        let cwd = self.cwd.clone().unwrap_or_default();
        let waited = host.wait_for(id, Wait::time(sleep.time), &cwd).await;
        // If that is not possible, the command sleeps as it always did.
        waited.ok()
    }

    /// Save what the call is about to start, if this tool has jobs.
    async fn new_job(&self, id: &str, command: &str) -> Result<Option<Box<dyn Job>>, String> {
        let Some(host) = &self.jobs else {
            return Ok(None);
        };
        let cwd = match &self.cwd {
            Some(cwd) => cwd.clone(),
            None => std::env::current_dir().unwrap_or_default(),
        };
        host.create(id, command, &cwd).await
    }

    async fn run(
        &self,
        launch: Option<&Launch>,
        id: &str,
        args: &Value,
        progress: ToolProgress,
    ) -> Result<AgentToolResult, String> {
        let timeout_ms = args
            .get("timeout_ms")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_TIMEOUT_MS);
        let long_sleep = self.long_sleep(args);
        if let Some(sleep) = &long_sleep {
            if let Some(waited) = self.only_wait(id, sleep).await {
                return Ok(waited);
            }
        }
        // Removed when this returns. A job has its own.
        let temporary_stages;
        let mut stages = None;
        let (mut command, job, execution_timeout_ms) = match self.invocation(args)? {
            Invocation::Command(cmd) => {
                let job = self.new_job(id, cmd).await?;
                stages = match &job {
                    Some(job) => Some(job.folder().path().join(STAGES)),
                    None => {
                        temporary_stages = stages_file(cmd);
                        temporary_stages.as_deref().map(Into::into)
                    }
                };
                let command = stages
                    .as_deref()
                    .and_then(|file| may_write(file, || pipeline_shell(cmd, file)));
                let command = command.unwrap_or_else(|| shell_command(cmd, Purpose::Shell));
                (guarded(command, launch), job, timeout_ms)
            }
            Invocation::Argv(tokens) => {
                // Direct execution: no shell, alias, function, expansion,
                // redirection, pipeline, or re-tokenization.
                let started = tokio::time::Instant::now();
                let program = login_path::resolve(
                    tokens[0],
                    self.cwd.as_deref(),
                    launch,
                    Duration::from_millis(timeout_ms),
                )
                .await
                .map_err(|()| format!("{TIMED_OUT} {timeout_ms}ms"))?;
                let Some((program, path)) = program else {
                    return Err(format!("'argv' executable '{}' was not found in the login-shell PATH (use 'command' otherwise)", tokens[0]));
                };
                let elapsed_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
                let remaining_ms = timeout_ms.saturating_sub(elapsed_ms);
                if remaining_ms == 0 {
                    return Err(format!("{TIMED_OUT} {timeout_ms}ms"));
                }
                let mut command = guarded(command(program, Purpose::Program).into(), launch);
                command.args(&tokens[1..]);
                // The executable was selected from the login shell's
                // post-profile PATH. Preserve that environment for
                // shebangs such as `#!/usr/bin/env node` as well.
                command.env("PATH", path);
                let job = self.new_job(id, &shell_words::join(&tokens)).await?;
                (command, job, remaining_ms)
            }
        };
        let mut not_started = None;
        if let (Some(host), Some(mut job)) = (&self.jobs, job) {
            if let Some(cwd) = &self.cwd {
                command.current_dir(cwd);
            }
            if let Some(launch) = launch {
                launch.follow(job.folder());
            }
            let own_limit = timeout_ms != DEFAULT_TIMEOUT_MS;
            let terms = job::Terms {
                limit: own_limit.then(|| Duration::from_millis(execution_timeout_ms)),
                reported_limit_ms: timeout_ms,
                background: in_background(args),
                // Nobody waits for it, so its result has to come by itself.
                sleeps: long_sleep.is_some() && host.goes_on_by_itself(),
            };
            let limit = terms.limit.unwrap_or(LONGEST);
            match job.start(command.into_std(), limit).await? {
                None => {
                    let folder = job.folder().clone();
                    let result = self.run_job(host.as_ref(), job, terms, progress).await;
                    if let Some(launch) = launch {
                        launch.started(folder.group());
                    }
                    return result;
                }
                Some(same) => command = same.into(),
            }
            not_started = Some(job);
        }
        let result = self.run_captured(
            command,
            launch,
            stages.as_deref(),
            execution_timeout_ms,
            timeout_ms,
            progress,
        );
        let result = result.await;
        // Not before: the folder of a job has the `stages`.
        drop(not_started);
        result
    }
}

pub(super) fn shell_command(cmd: impl AsRef<OsStr>, purpose: Purpose) -> Command {
    let mut command = Command::from(command("bash", purpose));
    command.arg("-lc").arg(cmd);
    command
}

/// A shell for a `cmd` with a pipeline. When it ends, it writes the exit code of
/// every stage of its last pipeline to the file, because its own exit code is
/// only that of the last stage.
///
/// Nothing else about `cmd` may change. A trap of the login files stays, and one
/// of `cmd` replaces this one. Options such as `set -e`, `-C` and `-x` neither
/// make it fail nor show it. What comes before `cmd` is short and on the same
/// line, because errors quote the first line and count lines.
///
/// Bash before 5.2 gets no trap. When the shell itself fails there, as `set -u`
/// makes it do for an unset variable, a trap can turn its exit code into 0, and
/// the script around a failed pipeline stage goes on.
fn pipeline_shell(cmd: &str, stages: &std::path::Path) -> Option<Command> {
    if !cfg!(unix) || !cmd.contains('|') {
        return None;
    }
    let path = shell_words::quote(stages.to_str()?);
    let action =
        format!(r#"{{ builtin echo "${{PIPESTATUS[@]}}" >|{path}; }} >/dev/null 2>&1 || :"#);
    let action = shell_words::quote(&action);
    let script = format!(r#"eval "$OCEAN_EXIT_TRAP"; {cmd}"#);
    let mut command = shell_command(script, Purpose::Shell);
    let is_old = r#"[ "${BASH_VERSINFO[0]}${BASH_VERSINFO[1]}" -lt 52 ]"#;
    let has_trap = r#"[ "$(trap -p EXIT)" ]"#;
    command.env(
        "OCEAN_EXIT_TRAP",
        format!("unset OCEAN_EXIT_TRAP; {is_old} || {has_trap} || trap {action} EXIT"),
    );
    Some(command)
}

/// Where the shell of a `cmd` with a pipeline can write the exit codes.
fn stages_file(cmd: &str) -> Option<tempfile::TempPath> {
    if !cfg!(unix) || !cmd.contains('|') {
        return None;
    }
    let file = tempfile::Builder::new().prefix("ocean-stages-").tempfile();
    Some(file.ok()?.into_temp_path())
}

/// What to say after the exit code if a stage before the last one failed. 141 is
/// no failure: that program was stopped because the next one had read enough, as
/// in `yes | head`.
pub(crate) fn hidden_failure(stages: &std::path::Path) -> Option<String> {
    let codes = std::fs::read_to_string(stages).ok()?;
    let codes = codes.trim_end();
    let (earlier, _last) = codes.rsplit_once(' ')?;
    let failed = earlier.split(' ').any(|code| !["0", "141"].contains(&code));
    failed.then(|| format!("; pipeline stages exited {codes}"))
}

/// Give `command` the delete guard's environment. Every process that a tool
/// call starts must go through here.
fn guarded(mut command: Command, launch: Option<&Launch>) -> Command {
    if let Some(launch) = launch {
        launch.apply(&mut command);
    }
    command
}

impl BashTool {
    /// Shared capture path for both modes: cwd, closed stdin, piped streams,
    /// timeout, `kill_on_drop`, exact byte capture, live output, bounded stream
    /// previews, and background processes. `command` comes from
    /// [`ocean_spawn::command`], and `stages` is the file of `pipeline_shell`.
    pub(super) async fn run_captured(
        &self,
        mut command: Command,
        launch: Option<&Launch>,
        stages: Option<&std::path::Path>,
        timeout_ms: u64,
        reported_timeout_ms: u64,
        progress: ToolProgress,
    ) -> Result<AgentToolResult, String> {
        // stdin is closed, not inherited: a command that prompts interactively
        // (sudo, a pager, `read`) fails fast instead of hanging until timeout.
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());
        // The command dies with its handles. Without this, a timed-out one — or
        // one whose turn is CANCELLED (the loop drops in-flight tool futures on
        // cancel) — kept running as an orphan forever: `sleep 600` outliving the
        // turn, a hung server surviving the session.
        let started = match &self.cwd {
            Some(cwd) => start_in(cwd, command, Group::start).await,
            None => Group::start(&mut command),
        };
        let (mut child, mut process_tree) = started.map_err(|e| format!("spawn: {e}"))?;
        if let Some(launch) = launch {
            launch.started(child.id());
        }
        let mut stdout_pipe = child.stdout.take().expect("stdout piped above");
        let mut stderr_pipe = child.stderr.take().expect("stderr piped above");

        let capture_cap = if self.artifacts.is_some() {
            MAX_DURABLE_ENTRY_BYTES
        } else {
            MAX_CAPTURE_BYTES
        };
        let (stdout, stderr) = (Mutex::default(), Mutex::default());
        let captured = || [&stdout, &stderr].map(|c| std::mem::take(&mut *lock(c)));
        // Only for a shell that has ended.
        let hidden = || stages.and_then(hidden_failure).unwrap_or_default();
        let mut output = Box::pin(maybe_done(async {
            tokio::join!(
                drain(&mut stdout_pipe, capture_cap, &stdout, progress.clone()),
                drain(&mut stderr_pipe, capture_cap, &stderr, progress.clone())
            );
        }));
        let in_background = tokio::select! {
            // The output goes first: once it is complete, nothing has run out of
            // time, even when a busy computer noticed both at the same moment.
            biased;
            status = async {
                // Drain both pipes before reaping the session leader. A descendant
                // can inherit a pipe and then leave the session; retaining the
                // unreaped leader prevents its PID/PGID from being reused while the
                // guard remains armed and the inherited pipe stays open.
                output.as_mut().await;
                child.wait().await
            } => {
                let status = status.map_err(|error| format!("wait: {error}"))?;
                // child.wait() succeeded, so this PID/PGID can eventually be
                // reused; never let the guard signal it after this point.
                process_tree.disarm();
                let [stdout, stderr] = captured();
                let code = status.code().unwrap_or(-1);
                return Ok(self.render(stdout, stderr, Some(code), &hidden()));
            }
            // Otherwise Tokio holds back even a timer once a task has done much in
            // one go, and output without a pause could always do that.
            ended = unconstrained(out_of_time(&process_tree, Duration::from_millis(timeout_ms))) => ended,
        };

        if in_background {
            // The command has ended, but something it started has its output open.
            // Let that run, as it would with its output in a file. Nothing here
            // awaits, so a halt stops either everything or nothing.
            drop(output);
            let [stdout, stderr] = captured();
            let left = match read_in_background(stdout_pipe, stderr_pipe, [&stdout, &stderr]) {
                Ok(log) => {
                    let stop = process_tree.stop_command();
                    let stop = stop.map_or(String::new(), |stop| format!("; stop it with: {stop}"));
                    let log = log.display();
                    format!(" is still running{stop}; any further output goes to {log}")
                }
                Err(error) => {
                    process_tree.kill();
                    format!(" was stopped: no log for its output: {error}")
                }
            };
            let status = child.try_wait().map_err(|error| format!("wait: {error}"))?;
            process_tree.disarm();
            let code = status.and_then(|status| status.code()).unwrap_or(-1);
            let note = format!("{}{BACKGROUND}{left}", hidden());
            return Ok(self.render(stdout, stderr, Some(code), &note));
        }

        process_tree.stop(output.as_mut()).await;
        // Without Unix sessions, this is all there is to kill.
        let _ = child.start_kill();
        let reaped = timeout(KILL_LIMIT, async {
            output.as_mut().await;
            child.wait().await
        })
        .await;
        // Otherwise the guard kills the process tree once more and
        // kill_on_drop also targets the direct child.
        if let Ok(Ok(_)) = reaped {
            process_tree.disarm();
        }
        let [stdout, stderr] = captured();
        Err(self.timed_out(stdout, stderr, reported_timeout_ms))
    }

    fn timed_out(&self, stdout: Capture, stderr: Capture, limit_ms: u64) -> String {
        let mut error = format!("{TIMED_OUT} {limit_ms}ms");
        if stdout.total > 0 || stderr.total > 0 {
            error.push('\n');
            // Said again at the end, which is all that some clients show.
            let note = format!("timed out after {limit_ms}ms");
            let result = self.render(stdout, stderr, None, &note);
            error.extend(result.content.iter().filter_map(|part| part.as_text()));
        }
        error
    }

    /// The result of a command that ended with the exit code `exit`, or that
    /// timed out (`None`). `note` is what else there is to say about its end.
    /// Bounded, because nothing shortens an error later.
    fn render(
        &self,
        stdout: Capture,
        stderr: Capture,
        exit: Option<i32>,
        note: &str,
    ) -> AgentToolResult {
        let exit_code = exit.map_or(String::new(), |code| format!("exit {code}"));
        let trailer = format!("\n[{exit_code}{note}]");
        // Preserve the ordinary text envelope for small complete UTF-8
        // captures, so eligible argv output can still be minimized.
        let printed = stdout.total.saturating_add(stderr.total);
        let small =
            printed.saturating_add(64 + note.len()) <= crate::capability::SPILL_THRESHOLD_BYTES;
        if let (true, Some(stdout), Some(stderr)) = (small, stdout.text(), stderr.text()) {
            let mut combined = stdout.to_owned();
            if !stderr.is_empty() {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str("[stderr]\n");
                combined.push_str(stderr);
            }
            combined.push_str(&trailer);
            return AgentToolResult::text(combined);
        }

        let mut combined = String::new();
        let mut streams = serde_json::Map::new();
        let mut capture_failed = false;
        let mut store = self.artifacts.as_ref().and_then(|store| store.lock().ok());
        // Keep the two previews below the transcript cap together. Only show
        // a valid UTF-8 prefix; invalid bytes are recoverable via byte reads.
        let captures = [("stdout", stdout), ("stderr", stderr)];
        let mut records = Vec::new();
        for (name, capture) in captures {
            let end = capture.bytes.len().min(SHOWN_BYTES);
            let prefix = &capture.bytes[..end];
            let prefix = &prefix[..prefix
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(prefix.len())];
            let shown = match std::str::from_utf8(prefix) {
                Ok(_) => prefix.len(),
                Err(error) => error.valid_up_to(),
            };
            let complete = capture.complete();
            capture_failed |= !complete;
            let ends = capture
                .text_so_far()
                .filter(|text| text.len() > SHOWN_BYTES)
                .map(|text| (head_and_tail(text), text.len()));
            let shown = ends.map_or(shown, |((head, _), _)| head);
            let tail = ends.map(|((_, start), end)| (start, end));
            combined.push_str(&format!(
                "[{name}]\n{}",
                std::str::from_utf8(&capture.bytes[..shown]).unwrap()
            ));
            if let Some((start, end)) = tail {
                if !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&format!(
                    "[... {} bytes not shown ...]\n{}",
                    start - shown,
                    std::str::from_utf8(&capture.bytes[start..end]).unwrap()
                ));
            }
            combined.push('\n');
            let id = if complete {
                store.as_mut().and_then(|store| {
                    store.put_capture(
                        if name == "stdout" {
                            "bash.stdout"
                        } else {
                            "bash.stderr"
                        },
                        capture.bytes,
                    )
                })
            } else {
                None
            };
            records.push((
                name,
                shown,
                tail,
                (!capture.failed).then_some(capture.total),
                complete,
                id,
            ));
        }
        for (name, shown, tail, total, complete, id) in records {
            // The second insertion may have evicted the first under quota.
            let id = id.filter(|id| store.as_ref().is_some_and(|store| store.get(id).is_some()));
            let next = id
                .as_ref()
                .and_then(|_| total.filter(|total| shown < *total).map(|_| shown));
            let reason = if !complete {
                "capture_failed"
            } else {
                "store_unavailable"
            };
            let recovery = match &id {
                Some(id) => format!("read artifact://{id}"),
                None => format!("full stream unavailable ({reason})"),
            };
            combined.push_str(&format!(
                "\n[{name}: bytes 0..{shown}{} of {}; {recovery}{}]",
                tail.map_or(String::new(), |(start, end)| format!(" and {start}..{end}")),
                total.map_or("unknown".into(), |n| n.to_string()),
                next.map_or(String::new(), |n| format!("; next byte_offset {n}"))
            ));
            streams.insert(
                name.into(),
                json!({
                    "unit": "bytes",
                    "shown": {"start": 0, "end": shown},
                    "shown_tail": tail.map(|(start, end)| json!({"start": start, "end": end})),
                    "total_bytes": total,
                    "capture_complete": complete,
                    "capture_failure": if complete { None } else if total.is_some() {
                        Some("capture_quota")
                    } else {
                        Some("pipe_io")
                    },
                    "next_offset": next,
                    "recovery": match id {
                        Some(id) => json!({"status": "artifact", "id": id}),
                        None => json!({"status": "unavailable", "reason": reason}),
                    }
                }),
            );
        }
        combined.push_str(&trailer);
        let mut result = AgentToolResult::text(combined);
        result.details = json!({"streams": streams, "exit_code": exit});
        result.with_output_meta(OutputMeta {
            complete: false,
            truncation: None,
            capture_failure: capture_failed.then(|| crate::output_meta::CaptureFailure {
                reason: "bash_stream_incomplete".into(),
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn capture_counts_past_quota_and_distinguishes_read_errors() {
        let capped = read_capped(&b"abcdef"[..], 3).await;
        assert_eq!(capped.bytes, b"abc");
        assert_eq!(capped.total, 6);
        assert!(!capped.failed);
        assert!(!capped.complete());

        struct Broken;
        impl tokio::io::AsyncRead for Broken {
            fn poll_read(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
                _: &mut tokio::io::ReadBuf<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Err(std::io::Error::other("pipe failure")))
            }
        }
        let failed = read_capped((&b"abc"[..]).chain(Broken), 10).await;
        assert_eq!(failed.bytes, b"abc");
        assert_eq!(failed.total, 3);
        assert!(failed.failed);
        assert!(!failed.complete());
    }

    #[test]
    fn a_long_text_is_cut_at_line_breaks_or_characters() {
        let lines = "123456789\n".repeat(2_000);
        assert_eq!(head_and_tail(&lines), (3_000, 13_000));
        let shifted = format!("abc{lines}de");
        assert_eq!(head_and_tail(&shifted), (2_993, 13_013));

        // The only line breaks would leave next to nothing of each part.
        let one_line = format!("a\n{}\n", "€".repeat(5_000));
        let (head, tail) = head_and_tail(&one_line);
        assert_eq!((head, tail), (2_999, 8_003));
        assert!(one_line.is_char_boundary(head) && one_line.is_char_boundary(tail));

        let (head, tail) = head_and_tail(&"x".repeat(SHOWN_BYTES + 1));
        assert_eq!((head, tail), (3_000, 3_001));
    }

    /// The limit ends here while the call waits for the last output.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_ended_in_time_has_not_timed_out() {
        let limit = BACKGROUND_AFTER.as_millis() as u64 - 100;
        let mut command = Command::from(command("sh", Purpose::Shell));
        command.args(["-c", "sleep 60 & echo now"]);
        let result = BashTool::new()
            .run_captured(command, None, None, limit, limit, ToolProgress::default())
            .await
            .unwrap();
        let text = result.content[0].as_text().unwrap();
        let note = format!("now\n\n[exit 0{BACKGROUND} is still running; stop it with: ");
        let note = text.strip_prefix(&note).expect(text);
        let (stop, log) = note.split_once("; any further output goes to ").unwrap();
        let stopped = Command::new("sh").args(["-c", stop]).status().await;
        assert!(stopped.unwrap().success(), "{stop}");
        std::fs::remove_file(log.trim_end_matches(']')).unwrap();
    }

    /// The process ends in time here, but the thread is busy until its time is up.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_process_that_has_ended_is_not_in_the_background() {
        let dir = tempfile::tempdir().unwrap();
        let ended = dir.path().join("ended");
        let mut command = Command::from(command("sh", Purpose::Shell));
        command.args(["-c", "(sleep 0.5; echo late; : > ended) & echo now"]);
        command.current_dir(dir.path());
        let tool = BashTool::new();
        let call = tool.run_captured(command, None, None, 60_000, 60_000, ToolProgress::default());
        let busy = async {
            sleep(Duration::from_millis(300)).await;
            while !ended.exists() {
                std::thread::sleep(Duration::from_millis(10));
            }
            std::thread::sleep(BACKGROUND_AFTER);
        };
        let (result, ()) = tokio::join!(call, busy);
        let result = result.unwrap();
        assert_eq!(result.content[0].as_text(), Some("now\nlate\n\n[exit 0]"));
    }

    /// The thread is busy here from the first look at the shell until its limit.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_end_of_a_shell_is_noticed_at_its_limit() {
        let mut command = Command::new("cat");
        let (mut child, mut tree) = Group::start(command.stdin(Stdio::piped())).unwrap();
        let busy = async {
            drop(child.stdin.take());
            while !tree.leader_has_ended() {
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let (ended, ()) = tokio::join!(out_of_time(&tree, Duration::from_millis(1)), busy);
        tree.disarm();
        assert!(ended);
        assert!(child.wait().await.unwrap().success());
    }

    /// It can be there to stop what the login files started.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_trap_of_the_login_files_stays() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join(".bash_profile"), "trap 'echo bye' EXIT").unwrap();
        let stages = stages_file("false | true").unwrap();
        let mut command = pipeline_shell("false | true", &stages).unwrap();
        command.env("HOME", home.path());
        let result = BashTool::new()
            .run_captured(
                command,
                None,
                Some(&stages),
                60_000,
                60_000,
                ToolProgress::default(),
            )
            .await
            .unwrap();
        assert_eq!(result.content[0].as_text(), Some("bye\n\n[exit 0]"));
    }

    #[cfg(unix)]
    #[test]
    fn a_long_log_starts_over() {
        let log = tempfile::Builder::new().append(true).tempfile().unwrap();
        append(log.as_file(), &vec![b'x'; LOG_BYTES as usize]);
        append(log.as_file(), b"y");
        let size = || log.as_file().metadata().unwrap().len();
        assert_eq!(size(), LOG_BYTES + 1);
        append(log.as_file(), b"z\n");
        append(log.as_file(), b"end");
        let text = std::fs::read_to_string(log.path()).unwrap();
        assert_eq!(text, "[earlier output was removed]\nz\nend");
    }

    #[test]
    fn tokenize_simple_command_splits_safe_single_commands() {
        let cases: &[(&str, &[&str])] = &[
            ("cargo test -p foo", &["cargo", "test", "-p", "foo"]),
            ("git status", &["git", "status"]),
            (
                r#"pytest tests/test_a.py -k "bar baz""#,
                &["pytest", "tests/test_a.py", "-k", "bar baz"],
            ),
            (
                "pytest tests/test_a.py -k 'bar baz'",
                &["pytest", "tests/test_a.py", "-k", "bar baz"],
            ),
            (
                "  cargo\ttest   -p ocean-runtime -- --nocapture  ",
                &["cargo", "test", "-p", "ocean-runtime", "--", "--nocapture"],
            ),
            (
                r#"cargo test --package="ocean-runtime""#,
                &["cargo", "test", "--package=ocean-runtime"],
            ),
            (r#"pytest -k "bar's baz""#, &["pytest", "-k", "bar's baz"]),
            (
                r#"pytest -k 'bar"s baz'"#,
                &["pytest", "-k", r#"bar"s baz"#],
            ),
            (r#"pytest -k """#, &["pytest", "-k", ""]),
            (
                "git log --format=%s -n 10",
                &["git", "log", "--format=%s", "-n", "10"],
            ),
        ];
        for (input, expected) in cases {
            let expected: Vec<String> = expected.iter().map(|s| (*s).to_owned()).collect();
            assert_eq!(
                tokenize_simple_command(input),
                Some(expected),
                "command: {input:?}"
            );
        }
    }

    #[test]
    fn tokenize_simple_command_rejects_shell_syntax_and_env_assignments() {
        let rejected = [
            "",
            "   \t  ",
            r#""""#,
            "'' cargo test",
            "cargo test | head",
            "git status || true",
            "ls && git log",
            "cargo test &",
            "git status; cargo test",
            "cargo test > out.txt",
            "cargo test < in.txt",
            "echo $HOME",
            "git $(echo status)",
            "pytest -k \"$FOO\"",
            "git `echo status`",
            "(git status)",
            "pytest -k \"(foo)\"",
            "git status\ncargo test",
            "git status\rcargo test",
            "pytest tests/*.py",
            "pytest tests/test_?.py",
            "pytest tests/test_[ab].py",
            "git -C ~/repo status",
            "git diff HEAD~1",
            "cargo test {a,b}",
            "\\git status",
            "pytest -k \"bar\\nbaz\"",
            "git status # comment",
            "git status\0",
            "git\x0bstatus",
            "'unterminated",
            r#"pytest -k "bar baz"#,
            "git status '",
            "FOO=1 cargo test",
            "FOO=1 BAR=2 cargo test",
            "FOO= cargo test",
            r#"FOO="1 2" cargo test"#,
            "RUST_BACKTRACE=1 cargo test -p foo",
        ];
        for cmd in rejected {
            assert_eq!(
                tokenize_simple_command(cmd),
                None,
                "must fail closed for {cmd:?}"
            );
        }
    }

    #[test]
    fn is_disallowed_shell_char_rejects_shell_syntax_and_allows_safe_chars() {
        let disallowed = [
            '|', '&', ';', '>', '<', '$', '`', '(', ')', '\n', '\r', '*', '?', '[', ']', '~', '{',
            '}', '\\', '#',
        ];
        for ch in disallowed {
            assert!(
                is_disallowed_shell_char(ch),
                "shell metacharacter {ch:?} must be disallowed"
            );
        }

        let control_chars = ['\u{0}', '\u{7}', '\u{1b}'];
        for ch in control_chars {
            assert!(
                is_disallowed_shell_char(ch),
                "control character {ch:?} must be disallowed"
            );
        }

        let allowed = ['\t', ' ', 'a', 'Z', '0', '9', '-', '_', '.', '/', '=', ':'];
        for ch in allowed {
            assert!(
                !is_disallowed_shell_char(ch),
                "safe character {ch:?} must be allowed"
            );
        }
    }

    #[test]
    fn minimizer_argv_supports_argv_and_simple_command_and_rejects_both() {
        assert_eq!(
            minimizer_argv(&json!({"argv": ["git", "status"]})),
            Some(vec!["git".into(), "status".into()])
        );
        assert_eq!(
            minimizer_argv(&json!({"command": "cargo test -p foo"})),
            Some(vec![
                "cargo".into(),
                "test".into(),
                "-p".into(),
                "foo".into()
            ])
        );
        assert_eq!(
            minimizer_argv(&json!({"command": "git status", "argv": []})),
            Some(vec!["git".into(), "status".into()])
        );
        assert_eq!(
            minimizer_argv(&json!({"command": "cargo test | head"})),
            None
        );
        assert_eq!(
            minimizer_argv(&json!({"command": "git status", "argv": ["git", "status"]})),
            None
        );
    }

    #[test]
    fn parse_argv_mode_args_accepts_valid_argv_and_command_with_empty_placeholders() {
        for program in ["git", "python3", "bash", "/usr/bin/git", "./run.sh", "Git"] {
            assert!(matches!(
                parse_argv_mode_args(&json!({"argv": [program, "--version"]})),
                Ok(Invocation::Argv(tokens)) if tokens == [program, "--version"]
            ));
        }

        for args in [
            json!({"argv": ["git", "status"], "command": ""}),
            json!({"argv": ["git", "status"], "command": "   \t  "}),
            json!({"argv": ["git", "status"], "command": null}),
        ] {
            assert!(matches!(
                parse_argv_mode_args(&args),
                Ok(Invocation::Argv(tokens)) if tokens == ["git", "status"]
            ));
        }

        for args in [
            json!({"command": "echo hi"}),
            json!({"command": "echo hi", "argv": []}),
            json!({"command": "echo hi", "argv": null}),
        ] {
            assert!(matches!(
                parse_argv_mode_args(&args),
                Ok(Invocation::Command("echo hi"))
            ));
        }
    }

    #[test]
    fn parse_argv_mode_args_rejects_missing_conflicting_and_wrong_type() {
        let cases = [
            (json!({}), "provide exactly one of 'command' or 'argv'"),
            (
                json!({"command": null, "argv": null}),
                "provide exactly one of 'command' or 'argv'",
            ),
            (
                json!({"command": "   ", "argv": []}),
                "provide exactly one of 'command' or 'argv'",
            ),
            (
                json!("git status"),
                "provide exactly one of 'command' or 'argv'",
            ),
            (
                json!({"command": "git status", "argv": ["git", "status"]}),
                "provide exactly one of 'command' or 'argv', not both",
            ),
            (json!({"command": 123}), "'command' must be a string"),
            (json!({"command": true}), "'command' must be a string"),
            (json!({"command": ["git"]}), "'command' must be a string"),
            (
                json!({"argv": "git status"}),
                "'argv' must be an array of strings",
            ),
            (json!({"argv": 42}), "'argv' must be an array of strings"),
            (
                json!({"argv": {"cmd": "git"}}),
                "'argv' must be an array of strings",
            ),
            (
                json!({"argv": ["git", 1]}),
                "'argv' must be an array of strings",
            ),
            (
                json!({"argv": [null]}),
                "'argv' must be an array of strings",
            ),
            (
                json!({"argv": ["git", true]}),
                "'argv' must be an array of strings",
            ),
            (json!({"argv": [""]}), "'argv' executable must not be empty"),
            (
                json!({"argv": ["", "status"]}),
                "'argv' executable must not be empty",
            ),
        ];
        for (payload, expected) in cases {
            assert_eq!(
                parse_argv_mode_args(&payload).err().as_deref(),
                Some(expected),
                "payload {payload}"
            );
        }
    }

    #[test]
    fn a_call_runs_beside_others_only_when_all_of_it_reads() {
        let (plain, argv) = (BashTool::new(), BashTool::new().with_argv_mode());
        let read = json!({"command": "cat a | head"});
        let write = json!({"command": "cat a; rm b"});
        for tool in [&plain, &argv] {
            assert_eq!(tool.concurrency_for(&read), Concurrency::Shared);
            assert_eq!(tool.concurrency_for(&write), Concurrency::Exclusive);
            assert_eq!(tool.concurrency_for(&json!({})), Concurrency::Exclusive);
        }
        let read = json!({"argv": ["ls"], "command": ""});
        assert_eq!(argv.concurrency_for(&read), Concurrency::Shared);
        assert_eq!(plain.concurrency_for(&read), Concurrency::Exclusive);
        // Only one of the two runs, so the other one must not count.
        let mixed = json!({"argv": ["ls"], "command": "rm a"});
        assert_eq!(argv.concurrency_for(&mixed), Concurrency::Exclusive);
        assert_eq!(plain.concurrency_for(&mixed), Concurrency::Exclusive);
        let write = json!({"argv": ["rm", "a"]});
        assert_eq!(argv.concurrency_for(&write), Concurrency::Exclusive);
    }

    #[test]
    fn argv_mode_off_by_default_and_on_after_with_argv_mode() {
        let tmp = tempfile::tempdir().unwrap();

        assert!(!BashTool::new().argv_mode());
        assert!(!BashTool::for_cwd(tmp.path().to_path_buf()).argv_mode());
        assert!(BashTool::new().with_argv_mode().argv_mode());
        assert!(BashTool::for_cwd(tmp.path().to_path_buf())
            .with_argv_mode()
            .argv_mode());
    }
}
