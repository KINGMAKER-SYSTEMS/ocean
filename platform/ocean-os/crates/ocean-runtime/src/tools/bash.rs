use std::ffi::OsStr;
use std::fs::File;
use std::future::Future;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use futures::future::maybe_done;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::task::unconstrained;
use tokio::time::{sleep, timeout, Duration};

use crate::artifacts::{SharedArtifacts, MAX_DURABLE_ENTRY_BYTES};
use crate::output_meta::OutputMeta;
use crate::tools::delete_guard::{self, DeleteGuard, Launch};
use crate::types::{AgentTool, AgentToolResult};

/// Retention bound for unbound commands and the separately capped login-PATH
/// probes. Artifact-enabled executions instead use the durable entry quota.
const MAX_CAPTURE_BYTES: usize = 2 * 1024 * 1024;

/// How much of a long stream a result shows.
const SHOWN_BYTES: usize = 10_000;
/// The same for the text of a command that did not simply succeed, whose end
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

/// How long the output of a command may stay open after the command itself has
/// ended. What has it open after that is a background process.
const BACKGROUND_AFTER: Duration = Duration::from_secs(1);

/// The log of a background process starts over when it is longer than this.
const LOG_BYTES: u64 = 8 * 1024 * 1024;

/// The `si_code` of a process that has ended: `CLD_EXITED`, `CLD_KILLED` and
/// `CLD_DUMPED`, which `libc` does not define for macOS.
#[cfg(unix)]
const ENDED: std::ops::RangeInclusive<i32> = 1..=3;

/// How the note on a background process starts, after the exit code.
pub(crate) const BACKGROUND: &str = "; a background process";

/// Programs that end by themselves when their input does, and may only then
/// print.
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

/// Unix shell commands run in their own Unix session. Dropping an in-flight
/// BashTool future (the runtime's Halt boundary) must terminate descendants as
/// well as the direct `bash` child; Tokio's `kill_on_drop` only targets that one
/// PID. Non-Unix platforms retain direct-child `kill_on_drop` behavior.
struct ProcessTreeGuard {
    /// The direct child, whose id is also that of the session and of its first
    /// process group. `None` once it has ended and what is left may go on.
    #[cfg(unix)]
    leader: Option<i32>,
}

/// The commands that turns wait for at this moment.
#[cfg(unix)]
struct Running {
    leaders: Vec<i32>,
    /// How many are being started and have no leader here yet.
    starting: usize,
    /// Whether [`kill_running_commands`] was called.
    ending: bool,
}

/// Never hold this while a command starts: that hangs in a folder on a disk that
/// does not answer, and every other command would hang with it.
#[cfg(unix)]
static RUNNING: Mutex<Running> = Mutex::new(Running {
    leaders: Vec::new(),
    starting: 0,
    ending: false,
});

/// How long [`kill_running_commands`] waits for commands that are being started.
/// One that takes longer runs nothing any more; see [`lead_session`].
#[cfg(unix)]
const START_LIMIT: Duration = Duration::from_secs(1);

/// Kill every command that a turn waits for. This is for a daemon that is about
/// to end without dropping its turns: the next one takes them for interrupted,
/// and a command must not go on beside a second try. What a command has left in
/// the background goes on.
///
/// The process has to end right after this. No command starts any more, and the
/// call of a killed one never returns, or its turn would do the next thing.
pub fn kill_running_commands() {
    #[cfg(unix)]
    {
        lock(&RUNNING).ending = true;
        let begin = std::time::Instant::now();
        loop {
            let (leaders, starting) = {
                let mut running = lock(&RUNNING);
                (std::mem::take(&mut running.leaders), running.starting)
            };
            kill_commands(leaders);
            if starting == 0 || begin.elapsed() > START_LIMIT {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Never returns once [`kill_running_commands`] was called.
async fn stay_if_the_process_ends() {
    #[cfg(unix)]
    if lock(&RUNNING).ending {
        std::future::pending::<()>().await;
    }
}

impl ProcessTreeGuard {
    /// Start `command` in a session of its own. Dropping the child kills it, and
    /// dropping the guard kills all of the command.
    fn start(command: &mut Command) -> std::io::Result<(Child, Self)> {
        command.kill_on_drop(true);
        #[cfg(not(unix))]
        return Ok((command.spawn()?, Self {}));
        #[cfg(unix)]
        {
            lead_session(command);
            {
                let mut running = lock(&RUNNING);
                if running.ending {
                    return Err(std::io::Error::other("the daemon is ending"));
                }
                running.starting += 1;
            }
            let child = command.spawn();
            let mut running = lock(&RUNNING);
            running.starting -= 1;
            let child = child?;
            let leader = child.id().and_then(|pid| i32::try_from(pid).ok());
            running.leaders.extend(leader);
            Ok((child, Self { leader }))
        }
    }

    fn disarm(&mut self) {
        #[cfg(unix)]
        if let Some(leader) = self.leader.take() {
            lock(&RUNNING).leaders.retain(|other| *other != leader);
        }
    }

    /// Whether the leader has ended. This does not reap it, so its id stays its
    /// own. Never true without Unix sessions.
    fn leader_has_ended(&self) -> bool {
        #[cfg(unix)]
        if let Some(leader) = self.leader {
            let question = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
            // SAFETY: zeros are a valid `siginfo_t`, and the system writes to
            // nothing else. It leaves them while the leader is running, but macOS
            // also answers for one that is only paused.
            return unsafe {
                let mut answer: libc::siginfo_t = std::mem::zeroed();
                libc::waitid(libc::P_PID, leader as libc::id_t, &mut answer, question) == 0
                    && ENDED.contains(&answer.si_code)
            };
        }
        false
    }

    /// Wait until the command has had its time: `limit`, or `BACKGROUND_AFTER`
    /// from the end of its leader. Returns whether the leader has ended.
    async fn out_of_time(&self, limit: Duration) -> bool {
        let end = async {
            while !self.leader_has_ended() {
                sleep(Duration::from_millis(100)).await;
            }
        };
        let ended = timeout(limit, end).await.is_ok() || self.leader_has_ended();
        if ended {
            sleep(BACKGROUND_AFTER).await;
        }
        ended
    }

    /// The shell command that stops what is still running, if that is in the
    /// session of the command.
    fn stop_command(&self) -> Option<String> {
        #[cfg(unix)]
        if let Some(leader) = self.leader {
            // SAFETY: this call only takes a number.
            let group = |member: Process| unsafe { libc::getpgid(member.pid) };
            let groups = members(leader).into_iter().map(group);
            // The answer for a process that has just ended is -1.
            let groups: std::collections::BTreeSet<i32> = groups.filter(|id| *id > 1).collect();
            let groups: String = groups.iter().map(|id| format!(" -{id}")).collect();
            return (!groups.is_empty()).then(|| format!("kill --{groups}"));
        }
        None
    }

    /// Kill a command that ran out of time, but let its pipe filters print:
    /// `cmd | tail` does so only once `cmd` has ended. Returns when `output` is
    /// complete or its time is up, with every process of the command killed. The
    /// leader must not be reaped yet, so that its id is still this command's.
    async fn stop(&self, output: impl Future<Output = ()>) {
        #[cfg(not(unix))]
        drop(output);
        #[cfg(unix)]
        let _ = timeout(FILTER_LIMIT, async {
            let filters = async {
                let mut pause = Duration::from_millis(10);
                let mut spared = Vec::new();
                while self
                    .leader
                    .is_some_and(|leader| kill_once(leader, Some(&mut spared)))
                {
                    sleep(pause).await;
                    pause *= 2;
                }
            };
            tokio::select! {
                biased;
                () = output => {}
                () = filters => {}
            }
        })
        .await;
        self.kill();
    }

    /// Kill every process of the command, as [`kill_commands`] does.
    fn kill(&self) {
        #[cfg(unix)]
        kill_commands(self.leader.into_iter().collect());
    }
}

/// Kill every process of the commands with these leaders. This blocks the thread
/// until they are gone: mostly a few milliseconds, and at most about 0.1 seconds.
#[cfg(unix)]
fn kill_commands(mut leaders: Vec<i32>) {
    for pause in [0, 1, 2, 4, 8, 16, 32, 64] {
        std::thread::sleep(Duration::from_millis(pause));
        leaders.retain(|leader| kill_once(*leader, None));
        if leaders.is_empty() {
            break;
        }
    }
}

/// Kill the processes that the command of `leader` has at this moment. Returns
/// whether there were any. If so, look again: a process can start another one
/// until it has really ended.
///
/// With a list of `spared` processes, pipe filters are added to it and live. A
/// filter stays one: when its input has ended, GNU awk opens another.
///
/// This must be SIGKILL, and a parent comes before its children: a shell that
/// outlives its child, or that handles a signal, goes on with the next command.
/// So does `awk` with `system`, so a filter that has a child is no filter.
#[cfg(unix)]
fn kill_once(leader: i32, spared: Option<&mut Vec<i32>>) -> bool {
    let members = members(leader);
    let spared = spared.map(|spared| {
        let filters = members.iter().filter(|member| member.filter);
        spared.extend(filters.map(|member| member.pid));
        spared.as_slice()
    });
    let spared = spared.unwrap_or_default();
    let has_child = |pid| members.iter().any(|member| member.parent == pid);
    let mut targets: Vec<i32> = members
        .iter()
        .filter(|member| !spared.contains(&member.pid) || has_child(member.pid))
        .map(|member| member.pid)
        .collect();
    if targets.len() == members.len() {
        // The whole group also has what was started since `members` looked, and
        // is all there is where the system does not list processes.
        targets.push(-leader);
    }
    for target in targets {
        // SAFETY: this call only takes numbers. An id does not belong to another
        // process yet, because the system gives them out in turn.
        unsafe {
            libc::kill(target, libc::SIGKILL);
        }
    }
    !members.is_empty()
}

impl Drop for ProcessTreeGuard {
    fn drop(&mut self) {
        self.kill();
        self.disarm();
    }
}

/// Start `command` in a session of its own. A process keeps its session when it
/// makes a process group, as `timeout` does, and when its parent has ended. One
/// that leaves it does so on purpose, as a server does that puts itself in the
/// background. The session has no terminal, also when the daemon has one, so a
/// password prompt fails instead of waiting for the time limit.
#[cfg(unix)]
fn lead_session(command: &mut Command) {
    let daemon = std::process::id();
    // SAFETY: both calls are allowed between fork and exec.
    unsafe {
        command.pre_exec(move || {
            // The process is in its folder now. That can take as long as a disk
            // does not answer, and nobody waits for the command of a daemon that
            // has ended.
            if libc::getppid() != daemon as i32 {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            match libc::setsid() {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            }
        });
    }
}

/// A process that has not ended.
#[cfg(unix)]
struct Process {
    pid: i32,
    parent: i32,
    /// Whether this is a pipe filter. A program that reads something else than a
    /// pipe is none: at the start of a pipeline, `tail -f` or `grep -r` would not
    /// end by itself. One that has closed its input may still have to print.
    filter: bool,
}

/// The processes in the session of `leader` that the daemon may kill, parents
/// before their children.
#[cfg(unix)]
fn members(leader: i32) -> Vec<Process> {
    let in_reach = |pid: &i32| {
        // SAFETY: these calls only take numbers, and signal 0 is only a question.
        unsafe { libc::getsid(*pid) == leader && libc::kill(*pid, 0) == 0 }
    };
    let members = all_processes().into_iter().filter(in_reach);
    parents_first(members.filter_map(about).collect())
}

#[cfg(unix)]
fn parents_first(mut rest: Vec<Process>) -> Vec<Process> {
    let pids: Vec<i32> = rest.iter().map(|process| process.pid).collect();
    let mut sorted: Vec<Process> = rest
        .extract_if(.., |process| !pids.contains(&process.parent))
        .collect();
    let mut next = 0;
    while let Some(parent) = sorted.get(next).map(|process| process.pid) {
        sorted.extend(rest.extract_if(.., |process| process.parent == parent));
        next += 1;
    }
    sorted
}

/// Whether a program has a filter's name. A `g` in front is the name that
/// Homebrew gives to the GNU version.
#[cfg(unix)]
fn is_filter_name(name: &str) -> bool {
    [Some(name), name.strip_prefix('g')]
        .into_iter()
        .flatten()
        .any(|name| PIPE_FILTERS.contains(&name))
}

/// The ids of all processes on this computer. Asks the system itself, because
/// `ps` can be missing and is slow on a busy computer.
#[cfg(target_os = "linux")]
fn all_processes() -> Vec<i32> {
    let folders = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    folders
        .filter_map(|folder| folder.file_name().to_str()?.parse().ok())
        .collect()
}

#[cfg(target_os = "macos")]
fn all_processes() -> Vec<i32> {
    // SAFETY: without a buffer, this only counts.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    // Twice as many, because more can start before the next call.
    let mut pids = vec![0_i32; 2 * usize::try_from(count).unwrap_or(0)];
    let size = std::mem::size_of_val(pids.as_slice()) as i32;
    // SAFETY: the system writes at most `size` bytes to `pids`.
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
    pids.truncate(count.try_into().unwrap_or(0));
    pids
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn all_processes() -> Vec<i32> {
    Vec::new()
}

/// What the system says about a process, or nothing if it has ended.
#[cfg(target_os = "linux")]
fn about(pid: i32) -> Option<Process> {
    // `pid (name) state parent ...`, where the name can hold anything.
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    let stat = String::from_utf8_lossy(&stat);
    let (start, rest) = stat.rsplit_once(") ")?;
    let name = start.split_once('(')?.1;
    let mut rest = rest.split(' ');
    let (state, parent) = (rest.next()?, rest.next()?.parse().ok()?);
    let reads_other = || {
        std::fs::read_link(format!("/proc/{pid}/fd/0"))
            .is_ok_and(|input| !input.to_string_lossy().starts_with("pipe:"))
    };
    (!matches!(state, "Z" | "X")).then(|| Process {
        pid,
        parent,
        filter: is_filter_name(name) && !reads_other(),
    })
}

#[cfg(target_os = "macos")]
fn about(pid: i32) -> Option<Process> {
    /// # Safety
    /// `T` must be what `proc_pidinfo` writes for `kind`.
    unsafe fn info<T>(pid: i32, kind: i32) -> Option<T> {
        let mut info = std::mem::MaybeUninit::<T>::uninit();
        let size = std::mem::size_of::<T>() as i32;
        let written = libc::proc_pidinfo(pid, kind, 0, info.as_mut_ptr().cast(), size);
        (written == size).then(|| info.assume_init())
    }

    // The system refuses the long form for a set-user-id program such as `top`.
    // SAFETY: this is the type for this kind.
    let process: libc::proc_bsdshortinfo = unsafe { info(pid, libc::PROC_PIDT_SHORTBSDINFO) }?;
    let name = process.pbsi_comm.iter().take_while(|byte| **byte != 0);
    let name: String = name.map(|byte| char::from(*byte as u8)).collect();
    let reads_other = || {
        // SAFETY: this is the type for the first entry of this list.
        let first: Option<libc::proc_fdinfo> = unsafe { info(pid, libc::PROC_PIDLISTFDS) };
        first.is_some_and(|file| {
            file.proc_fd == 0 && file.proc_fdtype != libc::PROX_FDTYPE_PIPE as u32
        })
    };
    Some(Process {
        pid,
        parent: process.pbsi_ppid as i32,
        filter: is_filter_name(&name) && !reads_other(),
    })
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn about(_pid: i32) -> Option<Process> {
    None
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

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn read_capped(stream: impl AsyncRead + Unpin, cap: usize) -> Capture {
    let capture = Mutex::default();
    drain(stream, cap, &capture).await;
    capture.into_inner().unwrap_or_else(PoisonError::into_inner)
}

/// Read `stream` to its end. What it gave so far is in `capture` even when this
/// future is dropped first.
async fn drain(mut stream: impl AsyncRead + Unpin, cap: usize, capture: &Mutex<Capture>) {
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
            }
        }
    }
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
        let result = self.run_guarded(id, &args).await;
        stay_if_the_process_ends().await;
        result
    }
}

impl BashTool {
    async fn run_guarded(&self, id: &str, args: &Value) -> Result<AgentToolResult, String> {
        let launch = match self.guard() {
            Some(guard) => {
                guard
                    .begin(self.cwd.as_deref(), self.session.as_deref(), id)
                    .await?
            }
            None => None,
        };
        let result = self.run(launch.as_ref(), args).await;
        match launch {
            Some(launch) => launch.finish(result),
            None => result,
        }
    }

    async fn run(&self, launch: Option<&Launch>, args: &Value) -> Result<AgentToolResult, String> {
        let timeout_ms = args
            .get("timeout_ms")
            .and_then(|v| v.as_u64())
            .unwrap_or(120_000);
        let invocation = if self.argv_mode {
            parse_argv_mode_args(args)?
        } else {
            let cmd = args.get("command").and_then(|v| v.as_str());
            Invocation::Command(cmd.ok_or("missing 'command'")?)
        };
        let (command, stages, execution_timeout_ms) = match invocation {
            Invocation::Command(cmd) => {
                let (command, stages) = pipeline_shell(cmd).unzip();
                let command = command.unwrap_or_else(|| shell_command(cmd));
                (guarded(command, launch), stages, timeout_ms)
            }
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
                (command, None, remaining_ms)
            }
        };
        self.run_captured(
            command,
            launch,
            stages.as_deref(),
            execution_timeout_ms,
            timeout_ms,
        )
        .await
    }
}

pub(super) fn shell_command(cmd: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new("bash");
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
fn pipeline_shell(cmd: &str) -> Option<(Command, tempfile::TempPath)> {
    if !cfg!(unix) || !cmd.contains('|') {
        return None;
    }
    let file = tempfile::Builder::new().prefix("ocean-stages-").tempfile();
    let stages = file.ok()?.into_temp_path();
    let path = shell_words::quote(stages.to_str()?);
    let action =
        format!(r#"{{ builtin echo "${{PIPESTATUS[@]}}" >|{path}; }} >/dev/null 2>&1 || :"#);
    let action = shell_words::quote(&action);
    let mut command = shell_command(format!(r#"eval "$OCEAN_EXIT_TRAP"; {cmd}"#));
    let is_old = r#"[ "${BASH_VERSINFO[0]}${BASH_VERSINFO[1]}" -lt 52 ]"#;
    let has_trap = r#"[ "$(trap -p EXIT)" ]"#;
    command.env(
        "OCEAN_EXIT_TRAP",
        format!("unset OCEAN_EXIT_TRAP; {is_old} || {has_trap} || trap {action} EXIT"),
    );
    Some((command, stages))
}

/// What to say after the exit code if a stage before the last one failed. 141 is
/// no failure: that program was stopped because the next one had read enough, as
/// in `yes | head`.
fn hidden_failure(stages: &std::path::Path) -> Option<String> {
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

    let Ok((mut child, mut process_tree)) = ProcessTreeGuard::start(&mut command) else {
        return Ok(None);
    };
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
            process_tree.disarm();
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
    /// timeout, Unix session, `kill_on_drop`, exact byte capture, bounded
    /// stream previews, and background processes. `stages` is the file of
    /// `pipeline_shell`.
    pub(super) async fn run_captured(
        &self,
        mut command: Command,
        launch: Option<&Launch>,
        stages: Option<&std::path::Path>,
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
        // The command dies with its handles. Without this, a timed-out one — or
        // one whose turn is CANCELLED (the loop drops in-flight tool futures on
        // cancel) — kept running as an orphan forever: `sleep 600` outliving the
        // turn, a hung server surviving the session.
        let (mut child, mut process_tree) =
            ProcessTreeGuard::start(&mut command).map_err(|e| format!("spawn: {e}"))?;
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
                drain(&mut stdout_pipe, capture_cap, &stdout),
                drain(&mut stderr_pipe, capture_cap, &stderr)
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
            ended = unconstrained(process_tree.out_of_time(Duration::from_millis(timeout_ms))) => ended,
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
        let mut error = format!("{TIMED_OUT} {reported_timeout_ms}ms");
        let [stdout, stderr] = captured();
        if stdout.total > 0 || stderr.total > 0 {
            error.push('\n');
            // Said again at the end, which is all that some clients show.
            let note = format!("timed out after {reported_timeout_ms}ms");
            let result = self.render(stdout, stderr, None, &note);
            error.extend(result.content.iter().filter_map(|part| part.as_text()));
        }
        Err(error)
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
        let simply_succeeded = exit == Some(0) && note.is_empty();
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
                .filter(|text| !simply_succeeded && text.len() > SHOWN_BYTES)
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
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 60 & echo now"]);
        let result = BashTool::new()
            .run_captured(command, None, None, limit, limit)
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
        let mut command = Command::new("sh");
        command.args(["-c", "(sleep 0.5; echo late; : > ended) & echo now"]);
        command.current_dir(dir.path());
        let tool = BashTool::new();
        let call = tool.run_captured(command, None, None, 60_000, 60_000);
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

    /// As in a folder on a disk that does not answer. The test runs again as a
    /// process of its own, which ends as a daemon does that must not wait.
    #[cfg(unix)]
    #[test]
    fn a_start_that_hangs_holds_up_no_other_command_and_not_the_end() {
        const RAN: &str = "OCEAN_BASH_HANGING_START";
        let Some(ran) = std::env::var_os(RAN) else {
            let folder = tempfile::tempdir().unwrap();
            let ran = folder.path().join("ran");
            let ended = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture", "--test-threads=1"])
                .arg("tools::bash::tests::a_start_that_hangs_holds_up_no_other_command_and_not_the_end")
                .env(RAN, &ran)
                // The hanging command has this output open too, so this also waits
                // for the end of that.
                .output()
                .unwrap();
            assert_eq!(ended.status.code(), Some(75), "{ended:?}");
            assert!(!ran.exists(), "it ran after its daemon had ended");
            return;
        };

        use std::os::fd::AsRawFd as _;
        // Reading ends when this process does.
        let (reader, writer) = std::io::pipe().unwrap();
        let pipe = (reader.as_raw_fd(), writer.as_raw_fd());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            tokio::spawn(async move {
                let mut command = Command::new("touch");
                command.arg(ran);
                // SAFETY: these calls are allowed between fork and exec.
                unsafe {
                    command.pre_exec(move || {
                        let mut byte = 0_u8;
                        libc::close(pipe.1);
                        libc::read(pipe.0, (&raw mut byte).cast(), 1);
                        Ok(())
                    });
                }
                let _ = ProcessTreeGuard::start(&mut command);
            });
            while lock(&RUNNING).starting == 0 {
                sleep(Duration::from_millis(5)).await;
            }
            let others = (0..8).map(|_| async {
                let command = json!({ "command": "echo hi" });
                BashTool::new().execute("", command).await.unwrap()
            });
            let others = timeout(Duration::from_secs(60), futures::future::join_all(others));
            assert_eq!(others.await.unwrap().len(), 8);
        });
        let begin = std::time::Instant::now();
        kill_running_commands();
        assert!(begin.elapsed() < Duration::from_secs(10));
        std::process::exit(75);
    }

    /// The thread is busy here from the first look at the shell until its limit.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_end_of_a_shell_is_noticed_at_its_limit() {
        let mut command = Command::new("cat");
        let (mut child, mut tree) = ProcessTreeGuard::start(command.stdin(Stdio::piped())).unwrap();
        let busy = async {
            drop(child.stdin.take());
            while !tree.leader_has_ended() {
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let (ended, ()) = tokio::join!(tree.out_of_time(Duration::from_millis(1)), busy);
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
        let (mut command, stages) = pipeline_shell("false | true").unwrap();
        command.env("HOME", home.path());
        let result = BashTool::new()
            .run_captured(command, None, Some(&stages), 60_000, 60_000)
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

    #[cfg(unix)]
    #[test]
    fn a_parent_comes_before_its_children() {
        let list = [
            // Started before its parent got a higher id.
            (99, 104),
            (104, 100),
            (100, 30),
            // Its parent has ended.
            (103, 1),
            (106, 105),
            (105, 100),
        ];
        let list = list.map(|(pid, parent)| Process {
            pid,
            parent,
            filter: false,
        });
        let sorted = parents_first(list.into());
        let sorted: Vec<i32> = sorted.iter().map(|process| process.pid).collect();
        assert_eq!(sorted, [100, 103, 104, 105, 99, 106]);
    }

    #[cfg(unix)]
    #[test]
    fn a_filter_is_known_by_its_name() {
        for name in ["tail", "gsed", "grep", "gawk"] {
            assert!(is_filter_name(name), "{name}");
        }
        for name in ["bash", "g", "", "tailscale", "ggrep2"] {
            assert!(!is_filter_name(name), "{name}");
        }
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
