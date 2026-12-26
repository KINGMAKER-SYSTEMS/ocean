//! Starts the programs that Ocean runs, and stops them together with everything
//! they started. It also asks the disk about a folder in which something is to run. Of
//! Ocean's crates it uses only ocean-core, so that the others can use it.

use std::ffi::OsStr;
use std::future::Future;
use std::process::Command;
#[cfg(unix)]
use std::sync::{Mutex, MutexGuard, PoisonError};
#[cfg(unix)]
use std::time::{Duration, Instant};

use tokio::process::Child;
#[cfg(unix)]
use tokio::time::{sleep, timeout};

pub mod folder;
pub mod walls;

/// How long the pipe filters of a stopped command may take to print.
#[cfg(unix)]
const FILTER_LIMIT: Duration = Duration::from_millis(500);

/// The `si_code` of a process that has ended: `CLD_EXITED`, `CLD_KILLED` and
/// `CLD_DUMPED`, which `libc` does not define for macOS.
#[cfg(unix)]
const ENDED: std::ops::RangeInclusive<i32> = EXITED..=3;
#[cfg(unix)]
const EXITED: i32 = 1;

/// Programs that end by themselves when their input does, and may only then
/// print.
#[cfg(unix)]
const PIPE_FILTERS: &[&str] = &[
    "tail", "head", "grep", "egrep", "rg", "sed", "awk", "sort", "uniq", "cut", "tr", "wc", "cat",
    "tee",
];

/// What a program is started for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// Shell source that a model wrote.
    Shell,
    /// A program and arguments that a model chose, without a shell.
    Program,
    /// A hook: a program that the owner wants to run when something happens.
    Hook,
    /// A question that Ocean itself has, such as where a program is.
    Probe,
    /// Git for the undo record: it reads a project and writes to Ocean's own data.
    Record,
    /// Ocean's own program that watches one command, also after Ocean has ended.
    Watcher,
    /// Ocean's own program that takes one file apart, which can come from anybody.
    Reader,
    /// A language server. All chats in a project share it, so nothing that holds for one
    /// chat may hold for it.
    LanguageServer,
}

tokio::task_local! {
    /// Whether the work of this task gives way; see [`giving_way`].
    static GIVES_WAY: bool;
}

/// Do `work`. If it `gives_way`, whatever a model starts in it takes processor time
/// only as far as other programs leave some. On a computer with time to spare it is
/// as fast as ever.
pub async fn giving_way<T>(gives_way: bool, work: impl Future<Output = T>) -> T {
    GIVES_WAY.scope(gives_way, work).await
}

fn gives_way() -> bool {
    GIVES_WAY.try_with(|gives_way| *gives_way).unwrap_or(false)
}

/// `work` for another thread, where it gives way as this task does and has its wall.
pub fn on_another_thread<T>(work: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let (gives_way, wall) = (gives_way(), walls::here());
    move || GIVES_WAY.sync_scope(gives_way, || walls::within(wall, work))
}

/// A command that will run `program`. Start it with [`Group::start`].
///
/// Every start names its purpose here, so that a limit on one kind of program needs
/// no other place. Inside [`giving_way`], what a model starts gets a lower priority, also
/// through the watcher of its command. Inside [`walls::behind`] it starts behind that
/// wall, and the watcher, which is Ocean's own, does not.
pub fn command(program: impl AsRef<OsStr>, purpose: Purpose) -> Command {
    let program = program.as_ref();
    let mut command = match purpose {
        Purpose::Shell | Purpose::Program => walls::command(program),
        _ => Command::new(program),
    };
    let from_a_model = matches!(
        purpose,
        Purpose::Shell | Purpose::Program | Purpose::Watcher
    );
    if from_a_model && gives_way() {
        lower_priority(&mut command);
    }
    command
}

/// How much further back than Ocean a program stands that gives way.
#[cfg(unix)]
const STEPS_BACK: libc::c_int = 10;

/// Everything that the program starts inherits this. Without Unix priorities it does
/// nothing.
fn lower_priority(command: &mut Command) {
    #[cfg(not(unix))]
    let _ = command;
    // SAFETY: the call only takes a number and is allowed between fork and exec.
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(|| {
            // If this fails, the program still does its work.
            libc::nice(STEPS_BACK);
            Ok(())
        });
    }
}

/// The groups that somebody waits for at this moment.
#[cfg(unix)]
struct Running {
    leaders: Vec<i32>,
    /// How many are being started and have no leader here yet.
    starting: usize,
    /// Whether [`kill_running_commands`] was called.
    ending: bool,
}

/// Never hold this while a program starts: that hangs in a folder on a disk that
/// does not answer, and every other start would hang with it.
#[cfg(unix)]
static RUNNING: Mutex<Running> = Mutex::new(Running {
    leaders: Vec::new(),
    starting: 0,
    ending: false,
});

#[cfg(unix)]
fn running() -> MutexGuard<'static, Running> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How long [`kill_running_commands`] waits for programs that are being started.
/// One that takes longer runs nothing any more; see [`lead_session`].
#[cfg(unix)]
const START_LIMIT: Duration = Duration::from_secs(1);

/// Kill every [`Group`] that is still armed. This is for a daemon that is about to
/// end without dropping its turns: the next one takes them for interrupted, and a
/// command must not go on beside a second try. What a command has left in the
/// background goes on.
///
/// The process has to end right after this. No group starts any more, and whoever
/// waited for a killed one must not go on; see [`stay_if_the_process_ends`].
pub fn kill_running_commands() {
    #[cfg(unix)]
    {
        running().ending = true;
        let begin = Instant::now();
        loop {
            let (leaders, starting) = {
                let mut running = running();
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

/// Never returns once [`kill_running_commands`] was called. Await this before the
/// result of a command goes to somebody who would do the next thing with it.
pub async fn stay_if_the_process_ends() {
    #[cfg(unix)]
    if running().ending {
        std::future::pending::<()>().await;
    }
}

/// A program and everything that it started. Dropping it kills them all, while
/// Tokio's `kill_on_drop` and `Child::kill` only reach the program. Without Unix
/// sessions it does nothing.
pub struct Group {
    /// The direct child, whose id is also that of the session and of its first
    /// process group. `None` once it has ended and what is left may go on.
    #[cfg(unix)]
    leader: Option<i32>,
}

impl Group {
    /// Start `command` in a Unix session of its own. Dropping the child kills it,
    /// and dropping the group kills all of the command.
    pub fn start(command: &mut tokio::process::Command) -> std::io::Result<(Child, Self)> {
        command.kill_on_drop(true);
        #[cfg(not(unix))]
        return Ok((command.spawn()?, Self {}));
        #[cfg(unix)]
        {
            lead_session(command.as_std_mut());
            {
                let mut running = running();
                if running.ending {
                    return Err(std::io::Error::other("Ocean is ending"));
                }
                running.starting += 1;
            }
            let child = command.spawn();
            let mut running = running();
            running.starting -= 1;
            let child = child?;
            let leader = child.id().and_then(|pid| i32::try_from(pid).ok());
            running.leaders.extend(leader);
            Ok((child, Self { leader }))
        }
    }

    /// Whether no process of the command is left. A leader that has ended does not
    /// count.
    #[cfg(unix)]
    pub fn is_empty(&self) -> bool {
        self.leader.is_none_or(|leader| members(leader).is_empty())
    }

    /// Let what is left go on. Call this once the program has been reaped,
    /// because its id can then belong to another process.
    pub fn disarm(&mut self) {
        #[cfg(unix)]
        if let Some(leader) = self.leader.take() {
            running().leaders.retain(|other| *other != leader);
        }
    }

    /// Whether the leader has ended. This does not reap it, so its id stays its
    /// own. Never true without Unix sessions.
    pub fn leader_has_ended(&self) -> bool {
        self.leader_exit().is_some()
    }

    /// The exit code of a leader that has ended, or -1 if a signal ended it. This
    /// does not reap it either.
    pub fn leader_exit(&self) -> Option<i32> {
        #[cfg(unix)]
        if let Some(leader) = self.leader {
            let question = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
            // SAFETY: zeros are a valid `siginfo_t`, and the system writes to
            // nothing else. It leaves them while the leader is running, but macOS
            // also answers for one that is only paused. One that has ended has a
            // status.
            return unsafe {
                let mut answer: libc::siginfo_t = std::mem::zeroed();
                let asked = libc::waitid(libc::P_PID, leader as libc::id_t, &mut answer, question);
                (asked == 0 && ENDED.contains(&answer.si_code)).then(|| match answer.si_code {
                    // macOS gives more than the 8 bits that `waitpid` keeps.
                    EXITED => answer.si_status() & 0xff,
                    _ => -1,
                })
            };
        }
        None
    }

    /// The shell command that stops what is still running, if that is in the
    /// session of the command.
    pub fn stop_command(&self) -> Option<String> {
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
    pub async fn stop(&self, output: impl Future<Output = ()>) {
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

    /// Kill every process of the command. This blocks the thread until they are
    /// gone: mostly a few milliseconds, and at most about 0.1 seconds.
    pub fn kill(&self) {
        #[cfg(unix)]
        kill_commands(self.leader.into_iter().collect());
    }
}

/// Start `command` in a Unix session of its own, so that it goes on when this
/// process ends. Nothing here ever kills it, and neither does
/// [`kill_running_commands`]. This is for a program of Ocean's own that watches a
/// command and has another way to be told to stop.
#[cfg(unix)]
pub fn start_apart(command: &mut Command) -> std::io::Result<std::process::Child> {
    if running().ending {
        return Err(std::io::Error::other("Ocean is ending"));
    }
    lead_session(command);
    command.spawn()
}

/// Kill every process of the commands with these leaders, as [`Group::kill`] does.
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
/// So does `awk` with `system`, so a filter that has a child is no filter. A wall
/// would take the filters behind it along, so it lives as long as they may.
#[cfg(unix)]
fn kill_once(leader: i32, spared: Option<&mut Vec<i32>>) -> bool {
    let members = members(leader);
    let spared = spared.map(|spared| {
        let filters = members.iter().filter(|member| member.filter || member.wall);
        spared.extend(filters.map(|member| member.pid));
        spared.as_slice()
    });
    let spared = spared.unwrap_or_default();
    let has_child = |member: &Process| {
        let mut parents = members.iter().map(|member| member.parent);
        !member.wall && parents.any(|parent| parent == member.pid)
    };
    let mut targets: Vec<i32> = members
        .iter()
        .filter(|member| !spared.contains(&member.pid) || has_child(member))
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

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
        self.disarm();
    }
}

/// Make the program the leader of a new Unix session.
///
/// A process keeps its session when it makes a process group, as `timeout` does,
/// and when its parent has ended. One that leaves it does so on purpose, as a
/// server does that puts itself in the background. The session has no terminal,
/// also when the daemon has one, so a password prompt fails instead of waiting for
/// the time limit.
#[cfg(unix)]
fn lead_session(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    let daemon = std::process::id();
    // SAFETY: these calls are allowed between fork and exec.
    unsafe {
        command.pre_exec(move || {
            // The process is in its folder now. That can take as long as a disk
            // does not answer, and nobody waits for the command of a daemon that
            // has ended.
            if libc::getppid() != daemon as i32 {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            lower_session();
            Ok(())
        });
    }
}

/// Linux can share the processor out between sessions first, and then a priority
/// counts only inside its session. So the new session gets the priority of its
/// leader. Where Linux does not do that, there is no such file. This may be called
/// between fork and exec.
#[cfg(target_os = "linux")]
fn lower_session() {
    // SAFETY: these calls take numbers, a constant path and a buffer that outlives
    // them, and are allowed between fork and exec.
    unsafe {
        let priority = libc::getpriority(libc::PRIO_PROCESS, 0);
        if !(1..=19).contains(&priority) {
            return;
        }
        let digits = [b'0' + (priority / 10) as u8, b'0' + (priority % 10) as u8];
        let file = libc::open(c"/proc/self/autogroup".as_ptr(), libc::O_WRONLY);
        if file != -1 {
            libc::write(file, digits.as_ptr().cast(), digits.len());
            libc::close(file);
        }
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
    /// Whether this only holds the wall around the command. It ends with that.
    wall: bool,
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
        wall: name == "bwrap",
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
        // It takes no process here.
        wall: false,
    })
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn about(_pid: i32) -> Option<Process> {
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn tokio_command(program: &str) -> tokio::process::Command {
        command(program, Purpose::Program).into()
    }

    #[tokio::test]
    async fn only_what_a_model_starts_in_work_that_gives_way_gets_a_lower_priority() {
        let priority = |purpose| async move {
            let mut shell: tokio::process::Command = command("sh", purpose).into();
            shell.args(["-c", "ps -o nice= -p $$"]);
            shell.stdout(std::process::Stdio::piped());
            let (child, mut group) = Group::start(&mut shell).unwrap();
            let output = timeout(Duration::from_secs(60), child.wait_with_output()).await;
            group.disarm();
            let output = output.unwrap().unwrap().stdout;
            let priority = String::from_utf8(output).unwrap();
            priority.trim().parse::<i32>().unwrap()
        };
        let normal = priority(Purpose::Shell).await;
        for purpose in [Purpose::Shell, Purpose::Program, Purpose::Watcher] {
            let lower = giving_way(true, priority(purpose)).await;
            assert_eq!(lower, normal + STEPS_BACK);
            assert_eq!(giving_way(false, priority(purpose)).await, normal);
        }
        for purpose in [Purpose::Probe, Purpose::Record, Purpose::LanguageServer] {
            assert_eq!(giving_way(true, priority(purpose)).await, normal);
        }

        let there = giving_way(true, async { on_another_thread(gives_way) }).await;
        assert!(std::thread::spawn(there).join().unwrap());
        assert!(!std::thread::spawn(on_another_thread(gives_way))
            .join()
            .unwrap());
    }

    /// As in a folder on a disk that does not answer. The test runs again as a
    /// process of its own, which ends as a daemon does that must not wait.
    #[test]
    fn a_start_that_hangs_holds_up_no_other_command_and_not_the_end() {
        const RAN: &str = "OCEAN_SPAWN_HANGING_START";
        let Some(ran) = std::env::var_os(RAN) else {
            let folder = tempfile::tempdir().unwrap();
            let ran = folder.path().join("ran");
            let ended = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture", "--test-threads=1"])
                .arg("tests::a_start_that_hangs_holds_up_no_other_command_and_not_the_end")
                .env(RAN, &ran)
                // The hanging command has this output open too, so this also waits
                // for the end of that.
                .output()
                .unwrap();
            assert_eq!(ended.status.code(), Some(75), "{ended:?}");
            assert!(!ran.exists(), "it ran after its daemon had ended");
            return;
        };

        // Dropping the runtime would wait for the hanging start, so nothing may
        // unwind here, and no fault may keep this process forever.
        std::panic::set_hook(Box::new(|panic| {
            eprintln!("{panic}");
            std::process::exit(101);
        }));
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(120));
            panic!("the daemon of this test does not come to its end");
        });

        let daemon = std::process::id() as i32;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap();
        let hang = move || {
            let mut command = tokio_command("touch");
            command.arg(&ran);
            // SAFETY: these calls are allowed between fork and exec.
            unsafe {
                command.pre_exec(move || {
                    // It hangs for as long as there is a daemon.
                    while libc::getppid() == daemon {
                        libc::poll(std::ptr::null_mut(), 0, 5);
                    }
                    Ok(())
                });
            }
            let _ = Group::start(&mut command);
        };
        runtime.block_on(async {
            // More than once, because a start can also fail: macOS sometimes ends a
            // process between fork and exec.
            while running().starting == 0 {
                let hang = hang.clone();
                tokio::spawn(async move { hang() });
                sleep(Duration::from_millis(200)).await;
            }
            for _ in 0..8 {
                let (mut child, mut group) = Group::start(&mut tokio_command("true")).unwrap();
                let ended = timeout(Duration::from_secs(60), child.wait()).await;
                assert!(ended.unwrap().unwrap().success());
                group.disarm();
            }
        });
        let begin = Instant::now();
        kill_running_commands();
        assert!(begin.elapsed() < Duration::from_secs(10));
        assert!(running().starting > 0, "the start did not hang to the end");
        std::process::exit(75);
    }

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
            wall: false,
        });
        let sorted = parents_first(list.into());
        let sorted: Vec<i32> = sorted.iter().map(|process| process.pid).collect();
        assert_eq!(sorted, [100, 103, 104, 105, 99, 106]);
    }

    #[test]
    fn a_filter_is_known_by_its_name() {
        for name in ["tail", "gsed", "grep", "gawk"] {
            assert!(is_filter_name(name), "{name}");
        }
        for name in ["bash", "g", "", "tailscale", "ggrep2"] {
            assert!(!is_filter_name(name), "{name}");
        }
    }
}
