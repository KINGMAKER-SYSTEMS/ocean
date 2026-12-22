use std::ffi::OsStr;
use std::future::Future;
use std::path::PathBuf;
use std::pin::pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use futures::future::maybe_done;
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::time::{timeout, Duration};

use crate::artifacts::{SharedArtifacts, MAX_DURABLE_ENTRY_BYTES};
use crate::output_meta::OutputMeta;
use crate::tools::delete_guard::{self, DeleteGuard, Launch};
use crate::types::{AgentTool, AgentToolResult};

/// Retention bound for unbound commands and the separately capped login-PATH
/// probes. Artifact-enabled executions instead use the durable entry quota.
const MAX_CAPTURE_BYTES: usize = 2 * 1024 * 1024;

/// How much of a long stream a result shows.
const SHOWN_BYTES: usize = 10_000;
/// The same for the text of a command that failed or timed out, whose end
/// usually says why.
const SHOWN_HEAD_BYTES: usize = 3_000;
const SHOWN_TAIL_BYTES: usize = SHOWN_BYTES - SHOWN_HEAD_BYTES;

/// How the error of a command that reached its time limit starts.
pub(crate) const TIMED_OUT: &str = "command timed out after";

/// How long a timed-out command may take to pass on its output: first the pipe
/// filters get this long to print, then what they printed to be read.
#[cfg(unix)]
const FILTER_LIMIT: Duration = Duration::from_millis(500);
const KILL_LIMIT: Duration = Duration::from_millis(200);
/// How often to look for processes that were started in the meantime.
#[cfg(unix)]
const KILL_INTERVAL: Duration = Duration::from_millis(10);

/// Programs that end by themselves when their input does, and may only then
/// print. A `g` in front is the name that Homebrew gives to the GNU version.
#[cfg(unix)]
const PIPE_FILTERS: &[&str] = &[
    "tail", "head", "grep", "egrep", "rg", "sed", "awk", "sort", "uniq", "cut", "tr", "wc", "cat",
    "tee",
];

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
}

/// Description offered when argv mode is enabled.
const ARGV_MODE_DESCRIPTION: &str =
    "Run a command. Provide exactly one of `command` (shell source run via \
`bash -lc <cmd>`) or `argv` (a program and its arguments executed directly, \
with no shell; the program must be cargo, git, gh, npm, npx, or pytest). \
Returns combined stdout/stderr and exit code.";

const ARGV_MODE_ELIGIBLE: &str = "cargo, git, gh, npm, npx, pytest";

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
            "timeout_ms": {"type": "integer", "default": 120000}
        }
    })
}

/// Which execution mode a validated argv-mode call selected.
enum Invocation<'a> {
    Command(&'a str),
    Argv(Vec<&'a str>),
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
                Some(&program) => {
                    if !matches!(program, "cargo" | "git" | "gh" | "npm" | "npx" | "pytest") {
                        return Err(format!("'argv' executable must be one of: {ARGV_MODE_ELIGIBLE} (use 'command' otherwise)"));
                    }
                    Ok(Invocation::Argv(tokens))
                }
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

    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;

    for ch in command.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            None => match ch {
                ' ' | '\t' => {
                    if in_token {
                        tokens.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                }
                '\'' | '"' => {
                    quote = Some(ch);
                    in_token = true;
                }
                _ => {
                    current.push(ch);
                    in_token = true;
                }
            },
        }
    }

    if quote.is_some() {
        return None;
    }
    if in_token {
        tokens.push(current);
    }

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

/// Unix shell commands run in their own process group. Dropping an in-flight
/// BashTool future (the runtime's Halt boundary) must terminate descendants as
/// well as the direct `bash` child; Tokio's `kill_on_drop` only targets that one
/// PID. Non-Unix platforms retain direct-child `kill_on_drop` behavior.
struct ProcessGroupGuard {
    #[cfg(unix)]
    pgid: Option<i32>,
}

impl ProcessGroupGuard {
    fn new(pid: Option<u32>) -> Self {
        #[cfg(not(unix))]
        let _ = pid;
        Self {
            #[cfg(unix)]
            pgid: pid.and_then(|pid| i32::try_from(pid).ok()),
        }
    }

    fn disarm(&mut self) {
        #[cfg(unix)]
        {
            self.pgid = None;
        }
    }

    /// Kill a command that ran out of time, but let its pipe filters print:
    /// `cmd | tail` does so only once `cmd` has ended. Returns when `output` is
    /// complete or its time is up, with every process of the group killed. The
    /// group leader must not be reaped yet, so that the group is still this
    /// command's.
    async fn stop(&self, output: impl Future<Output = ()>) {
        #[cfg(not(unix))]
        let _ = output;
        #[cfg(unix)]
        if let Some(group) = self.pgid {
            let filters = async {
                while kill_all_but_filters(group) {
                    tokio::time::sleep(KILL_INTERVAL).await;
                }
            };
            let _ = timeout(FILTER_LIMIT, async {
                tokio::select! {
                    biased;
                    () = output => {}
                    () = filters => {}
                }
            })
            .await;
        }
        self.kill();
    }

    fn kill(&self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            // SAFETY: `pgid` is the positive PID returned for the child we
            // spawned after requesting process_group(0). Negating it asks kill
            // to signal that child-owned group. ESRCH is an already-dead group.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Kill the processes of `group` that are not pipe filters. Without a filter it
/// does nothing and returns false: then the whole group can be killed at once.
#[cfg(unix)]
fn kill_all_but_filters(group: i32) -> bool {
    let members = members(group);
    let order = kill_order(&members);
    if order.len() == members.len() {
        return false;
    }
    for pid in order {
        // SAFETY: these calls only take numbers. A process that ended since the
        // list was made is not in the group any more, even if its id is used
        // again.
        unsafe {
            if libc::getpgid(pid) == group {
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
    true
}

/// The processes to kill. This must be SIGKILL, and a parent comes before its
/// children: a shell that outlives its child, or that handles a signal, goes on
/// with the next command. So does `awk` with `system`, so a filter that has a
/// child is no filter.
#[cfg(unix)]
fn kill_order(members: &[Member]) -> Vec<i32> {
    let is_filter = |member: &&Member| {
        let name = member.name.as_str();
        [Some(name), name.strip_prefix('g')]
            .into_iter()
            .flatten()
            .any(|name| PIPE_FILTERS.contains(&name))
            && !members.iter().any(|child| child.parent == member.pid)
    };
    let parent = |pid| members.iter().find(|m| m.pid == pid).map(|m| m.parent);
    let depth = |pid| {
        std::iter::successors(parent(pid), |pid| parent(*pid))
            .take(members.len())
            .count()
    };
    let doomed = members.iter().filter(|member| !is_filter(member));
    let mut order: Vec<_> = doomed.map(|member| member.pid).collect();
    order.sort_by_cached_key(|pid| depth(*pid));
    order
}

/// A process of a command that has not ended.
#[cfg(unix)]
struct Member {
    pid: i32,
    parent: i32,
    name: String,
}

/// The processes of `group`, or nothing when the system does not say. Asks the
/// system itself, because `ps` can be missing and is slow on a busy computer.
#[cfg(target_os = "linux")]
fn members(group: i32) -> Vec<Member> {
    let folders = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    folders
        .filter_map(|folder| folder.file_name().to_str()?.parse().ok())
        // SAFETY: this call only takes a number.
        .filter(|pid| unsafe { libc::getpgid(*pid) } == group)
        .filter_map(|pid| {
            // `pid (name) state parent ...`, where the name can hold anything.
            let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
            let stat = String::from_utf8_lossy(&stat);
            let (start, rest) = stat.rsplit_once(") ")?;
            let mut rest = rest.split(' ');
            let (state, parent) = (rest.next()?, rest.next()?.parse().ok()?);
            let name = start.split_once('(')?.1.to_owned();
            (!matches!(state, "Z" | "X")).then_some(Member { pid, parent, name })
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn members(group: i32) -> Vec<Member> {
    let mut pids = vec![0_i32; 4096];
    let size = std::mem::size_of_val(pids.as_slice()) as i32;
    // SAFETY: the system writes at most `size` bytes to `pids`.
    let count = unsafe { libc::proc_listpgrppids(group, pids.as_mut_ptr().cast(), size) };
    pids.truncate(count.try_into().unwrap_or(0));
    pids.into_iter()
        .filter_map(|pid| {
            // SAFETY: a structure of numbers, of which the system writes at
            // most `size` bytes. It writes nothing for a process that ended.
            let (info, written, size) = unsafe {
                let mut info: libc::proc_bsdinfo = std::mem::zeroed();
                let size = std::mem::size_of_val(&info) as i32;
                let to = std::ptr::from_mut(&mut info).cast();
                let written = libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, to, size);
                (info, written, size)
            };
            let name = info.pbi_comm.iter().take_while(|byte| **byte != 0);
            (written == size).then(|| Member {
                pid,
                parent: info.pbi_ppid as i32,
                name: name.map(|byte| char::from(*byte as u8)).collect(),
            })
        })
        .collect()
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn members(_group: i32) -> Vec<Member> {
    Vec::new()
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
}

/// A bounded byte capture. EOF is distinct from an I/O failure, and
/// counting continues after the retention quota has been exhausted.
#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
    total: usize,
    eof: bool,
}

impl Capture {
    fn complete(&self) -> bool {
        self.eof && self.bytes.len() == self.total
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

async fn read_capped<R: tokio::io::AsyncRead + Unpin>(stream: R, cap: usize) -> Capture {
    let capture = Mutex::default();
    drain(stream, cap, &capture).await;
    capture.into_inner().unwrap_or_else(PoisonError::into_inner)
}

/// Read `stream` to its end. What it gave so far is in `capture` even when this
/// future is dropped first.
async fn drain<R: tokio::io::AsyncRead + Unpin>(
    mut stream: R,
    cap: usize,
    capture: &Mutex<Capture>,
) {
    let mut buf = [0u8; 8192];
    loop {
        let read = stream.read(&mut buf).await;
        let mut capture = lock(capture);
        match read {
            Ok(0) => {
                capture.eof = true;
                break;
            }
            Err(_) => break,
            Ok(n) => {
                capture.total = capture.total.saturating_add(n);
                let take = n.min(cap - capture.bytes.len());
                capture.bytes.extend_from_slice(&buf[..take]);
            }
        }
    }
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
    fn execute_timeout(&self, args: &Value) -> std::time::Duration {
        // The first call can wait for the delete guard's self-test.
        let guard_wait = if self.guard().is_some() { 35 } else { 0 };
        Duration::from_millis(
            args.get("timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(120_000),
        )
        .saturating_add(Duration::from_secs(30 + guard_wait))
    }

    fn name(&self) -> &str {
        "bash"
    }
    fn requires_permission(&self) -> bool {
        true
    }
    fn description(&self) -> &str {
        if self.argv_mode {
            ARGV_MODE_DESCRIPTION
        } else {
            "Run a shell command via `bash -lc <cmd>`. Returns combined stdout/stderr and exit code."
        }
    }
    fn parameters(&self) -> Value {
        if self.argv_mode {
            return argv_mode_parameters();
        }
        json!({
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "timeout_ms": {"type": "integer", "default": 120000}
            },
            "required": ["command"]
        })
    }
    async fn execute(&self, id: &str, args: Value) -> Result<AgentToolResult, String> {
        let launch = match self.guard() {
            Some(guard) => {
                guard
                    .begin(self.cwd.as_deref(), self.session.as_deref(), id)
                    .await?
            }
            None => None,
        };
        let result = self.run(launch.as_ref(), &args).await;
        match launch {
            Some(launch) => launch.finish(result),
            None => result,
        }
    }
}

impl BashTool {
    async fn run(&self, launch: Option<&Launch>, args: &Value) -> Result<AgentToolResult, String> {
        let timeout_ms = args
            .get("timeout_ms")
            .and_then(|v| v.as_u64())
            .unwrap_or(120_000);
        let (command, execution_timeout_ms) = if self.argv_mode {
            match parse_argv_mode_args(args)? {
                Invocation::Command(cmd) => (guarded(shell_command(cmd), launch), timeout_ms),
                Invocation::Argv(tokens) => {
                    // Direct execution: no shell, alias, function, expansion,
                    // redirection, pipeline, or re-tokenization.
                    let started = tokio::time::Instant::now();
                    let program = resolve_login_path(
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
                    let mut command = guarded(Command::new(program), launch);
                    command.args(&tokens[1..]);
                    // The executable was selected from the login shell's
                    // post-profile PATH. Preserve that environment for
                    // shebangs such as `#!/usr/bin/env node` as well.
                    command.env(
                        "PATH",
                        launch.map_or(path.clone(), |l| l.search_path(&path)),
                    );
                    (command, remaining_ms)
                }
            }
        } else {
            let cmd = args
                .get("command")
                .and_then(|v| v.as_str())
                .ok_or("missing 'command'")?;
            (guarded(shell_command(cmd), launch), timeout_ms)
        };
        self.run_captured(command, launch, execution_timeout_ms, timeout_ms)
            .await
    }
}

pub(super) fn shell_command(cmd: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new("bash");
    command.arg("-lc").arg(cmd);
    command
}

/// Give `command` the delete guard's environment. Every process that a tool
/// call starts must go through here.
fn guarded(mut command: Command, launch: Option<&Launch>) -> Command {
    if let Some(launch) = launch {
        launch.apply(&mut command);
    }
    command
}

/// Resolve an allowlisted bare name through the login-shell PATH in the turn cwd.
/// Independent complete probes must agree, preventing ordinary startup output
/// or function/command shadowing from forging the final framed path.
async fn resolve_login_path(
    program: &str,
    cwd: Option<&std::path::Path>,
    launch: Option<&Launch>,
    timeout: Duration,
) -> Result<Option<(PathBuf, String)>, ()> {
    let started = tokio::time::Instant::now();
    let Some(builtin_probe) =
        resolve_login_path_probe(program, cwd, launch, false, started, timeout).await?
    else {
        return Ok(None);
    };
    let Some(command_probe) =
        resolve_login_path_probe(program, cwd, launch, true, started, timeout).await?
    else {
        return Ok(None);
    };
    Ok((builtin_probe == command_probe).then_some(builtin_probe))
}

async fn resolve_login_path_probe(
    program: &str,
    cwd: Option<&std::path::Path>,
    launch: Option<&Launch>,
    command_dispatch: bool,
    started: tokio::time::Instant,
    timeout: Duration,
) -> Result<Option<(PathBuf, String)>, ()> {
    let dispatch = if command_dispatch {
        "command builtin"
    } else {
        "\\builtin"
    };
    let script = format!(
        "login_cwd=$({dispatch} pwd -P) || exit 1; resolved=$({dispatch} type -P -- {program}) || exit 1; case \"$resolved\" in /*) absolute=\"$resolved\" ;; *) absolute=\"$login_cwd/$resolved\" ;; esac; {dispatch} printf '\\000%s\\000%s\\000%s\\000' \"$absolute\" \"$PATH\" \"$login_cwd\""
    );
    let mut command = guarded(shell_command(script), launch);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    command.stdin(Stdio::null());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::null());
    #[cfg(unix)]
    command.process_group(0);
    command.kill_on_drop(true);

    let Ok(mut child) = command.spawn() else {
        return Ok(None);
    };
    let mut process_group = ProcessGroupGuard::new(child.id());
    let Some(stdout) = child.stdout.take() else {
        return Ok(None);
    };
    let probe = async {
        let capture = read_capped(stdout, MAX_CAPTURE_BYTES).await;
        let truncated = !capture.complete();
        let stdout = capture.bytes;
        let status = child.wait().await;
        (stdout, truncated, status)
    };
    let Some(remaining) = timeout.checked_sub(started.elapsed()) else {
        return Err(());
    };
    let (stdout, truncated, status) = match tokio::time::timeout(remaining, probe).await {
        Ok((stdout, truncated, Ok(status))) => {
            process_group.disarm();
            (stdout, truncated, status)
        }
        Ok((_stdout, _truncated, Err(_))) => return Ok(None),
        Err(_) => return Err(()),
    };
    if truncated || !status.success() {
        return Ok(None);
    }
    let cwd_end = stdout.iter().rposition(|byte| *byte == 0);
    let Some(cwd_end) = cwd_end else {
        return Ok(None);
    };
    let cwd_start = stdout[..cwd_end].iter().rposition(|byte| *byte == 0);
    let Some(cwd_start) = cwd_start else {
        return Ok(None);
    };
    let path_end = cwd_start;
    let path_start = stdout[..path_end].iter().rposition(|byte| *byte == 0);
    let Some(path_start) = path_start else {
        return Ok(None);
    };
    let executable_end = path_start;
    let executable_start = stdout[..executable_end].iter().rposition(|byte| *byte == 0);
    let Some(executable_start) = executable_start else {
        return Ok(None);
    };
    let resolved = std::str::from_utf8(&stdout[executable_start + 1..executable_end]).ok();
    let Some(resolved) = resolved else {
        return Ok(None);
    };
    let raw_path = std::str::from_utf8(&stdout[path_start + 1..path_end]).ok();
    let Some(raw_path) = raw_path else {
        return Ok(None);
    };
    let login_cwd = std::str::from_utf8(&stdout[cwd_start + 1..cwd_end]).ok();
    let Some(login_cwd) = login_cwd else {
        return Ok(None);
    };
    let login_cwd = PathBuf::from(login_cwd);
    if !login_cwd.is_absolute() {
        return Ok(None);
    }
    let needs_login_cwd = raw_path.is_empty()
        || raw_path
            .split(':')
            .any(|entry| !PathBuf::from(entry).is_absolute());
    if needs_login_cwd && login_cwd.to_string_lossy().contains(':') {
        // A colon cannot be represented inside a PATH component, so passing
        // an absolute rewrite would change which helper the login PATH names.
        return Ok(None);
    }
    // The direct child runs in the turn cwd, which may differ from the login
    // profile's cwd. Make PATH entries retain the directory they denoted in
    // that profile, including empty entries (the shell's current directory).
    let search_path = if raw_path.is_empty() {
        // Bash treats an empty PATH as the current directory for command
        // lookup; preserve that meaning after the direct child returns to the
        // turn cwd.
        login_cwd.to_string_lossy().into_owned()
    } else {
        raw_path
            .split(':')
            .map(|entry| {
                let entry = PathBuf::from(if entry.is_empty() { "." } else { entry });
                if entry.is_absolute() {
                    entry
                } else {
                    login_cwd.join(entry)
                }
            })
            .map(|entry| entry.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(":")
    };
    let executable = PathBuf::from(resolved);
    Ok(executable
        .is_absolute()
        .then_some((executable, search_path)))
}

impl BashTool {
    /// Shared capture path for both modes: cwd, closed stdin, piped streams,
    /// timeout, Unix process group, `kill_on_drop`, exact byte capture, and
    /// bounded stream previews.
    pub(super) async fn run_captured(
        &self,
        mut command: Command,
        launch: Option<&Launch>,
        timeout_ms: u64,
        reported_timeout_ms: u64,
    ) -> Result<AgentToolResult, String> {
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }
        // stdin is closed, not inherited: a command that prompts interactively
        // (sudo, a pager, `read`) fails fast instead of hanging until timeout.
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());
        #[cfg(unix)]
        command.process_group(0);
        // The child dies with its handle. Without this, a timed-out command —
        // or one whose turn is CANCELLED (the loop drops in-flight tool futures
        // on cancel) — kept running as an orphan forever: `sleep 600` outliving
        // the turn, a hung server surviving the session.
        command.kill_on_drop(true);

        let mut child = command.spawn().map_err(|e| format!("spawn: {e}"))?;
        let mut process_group = ProcessGroupGuard::new(child.id());
        if let Some(launch) = launch {
            launch.started(child.id());
        }
        let stdout_pipe = child.stdout.take().expect("stdout piped above");
        let stderr_pipe = child.stderr.take().expect("stderr piped above");

        let capture_cap = if self.artifacts.is_some() {
            MAX_DURABLE_ENTRY_BYTES
        } else {
            MAX_CAPTURE_BYTES
        };
        let (stdout, stderr) = (Mutex::default(), Mutex::default());
        let mut output = pin!(maybe_done(async {
            tokio::join!(
                drain(stdout_pipe, capture_cap, &stdout),
                drain(stderr_pipe, capture_cap, &stderr)
            );
        }));
        let finished = timeout(Duration::from_millis(timeout_ms), async {
            // Drain both pipes before reaping the group leader. A descendant
            // can inherit a pipe and then escape the process group; retaining
            // the unreaped leader prevents its PID/PGID from being reused while
            // the guard remains armed and the inherited pipe stays open.
            output.as_mut().await;
            child.wait().await
        })
        .await;
        if finished.is_err() {
            process_group.stop(output.as_mut()).await;
            // Where there are no process groups, this is all there is to kill.
            let _ = child.start_kill();
            let reaped = timeout(KILL_LIMIT, async {
                output.as_mut().await;
                child.wait().await
            })
            .await;
            // Otherwise the process-group guard kills the group once more and
            // kill_on_drop also targets the direct child.
            if let Ok(Ok(_)) = reaped {
                process_group.disarm();
            }
        }
        let [stdout, stderr] = [&stdout, &stderr].map(|c| std::mem::take(&mut *lock(c)));
        let status = match finished {
            Ok(Ok(status)) => {
                // child.wait() succeeded, so this PID/PGID can eventually be
                // reused; never let the guard signal it after this point.
                process_group.disarm();
                status
            }
            Ok(Err(error)) => return Err(format!("wait: {error}")),
            Err(_) => {
                let mut error = format!("{TIMED_OUT} {reported_timeout_ms}ms");
                if stdout.total > 0 || stderr.total > 0 {
                    error.push('\n');
                    let result = self.render(stdout, stderr, None);
                    error.extend(result.content.iter().filter_map(|part| part.as_text()));
                }
                return Err(error);
            }
        };
        Ok(self.render(stdout, stderr, Some(status.code().unwrap_or(-1))))
    }

    /// The result of a command that ended with the exit code `exit`, or that
    /// timed out (`None`). Bounded, because nothing shortens an error later.
    fn render(&self, stdout: Capture, stderr: Capture, exit: Option<i32>) -> AgentToolResult {
        let trailer = exit.map_or(String::new(), |code| format!("\n[exit {code}]"));
        // Preserve the ordinary text envelope for small complete UTF-8
        // captures, so eligible argv output can still be minimized.
        let small = stdout.total.saturating_add(stderr.total).saturating_add(64)
            <= crate::capability::SPILL_THRESHOLD_BYTES;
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
                .filter(|text| exit != Some(0) && text.len() > SHOWN_BYTES)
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
                capture.eof.then_some(capture.total),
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
        assert!(capped.eof);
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
        assert!(!failed.eof);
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

    #[cfg(unix)]
    #[test]
    fn a_command_is_killed_from_its_shell_down_without_its_filters() {
        let list = [
            (105, 104, "sleep"),
            (104, 100, "build tool"),
            (100, 50, "bash"),
            (103, 1, "server"),
            (102, 100, "tail"),
            (106, 100, "gsed"),
            (107, 100, "awk"),
            (108, 107, "sh"),
            (109, 108, "grep"),
            (110, 100, "g"),
        ];
        let members = list.map(|(pid, parent, name)| Member {
            pid,
            parent,
            name: name.into(),
        });
        // `awk` runs a command, so it is not left to go on with the next one.
        assert_eq!(kill_order(&members), [100, 103, 104, 107, 110, 105, 108]);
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
        for program in ["cargo", "git", "gh", "npm", "npx", "pytest"] {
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
    fn parse_argv_mode_args_rejects_missing_conflicting_wrong_type_and_ineligible() {
        let ineligible_err = format!(
            "'argv' executable must be one of: {ARGV_MODE_ELIGIBLE} (use 'command' otherwise)"
        );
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
            (
                json!({"argv": ["bash", "-lc", "echo hi"]}),
                ineligible_err.as_str(),
            ),
            (
                json!({"argv": ["/usr/bin/git", "status"]}),
                ineligible_err.as_str(),
            ),
            (json!({"argv": ["Git", "status"]}), ineligible_err.as_str()),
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
