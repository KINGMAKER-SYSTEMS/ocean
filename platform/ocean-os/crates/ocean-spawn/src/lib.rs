//! Starts the programs that Ocean runs, and stops them together with everything
//! they started. Has no Ocean dependencies, so that every crate can use it.

use std::ffi::OsStr;
use std::future::Future;
use std::process::Command;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use tokio::time::{sleep, timeout};

/// How long the pipe filters of a stopped command may take to print.
#[cfg(unix)]
const FILTER_LIMIT: Duration = Duration::from_millis(500);

/// The `si_code` of a process that has ended: `CLD_EXITED`, `CLD_KILLED` and
/// `CLD_DUMPED`, which `libc` does not define for macOS.
#[cfg(unix)]
const ENDED: std::ops::RangeInclusive<i32> = 1..=3;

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
    /// A question that Ocean itself has, such as where a program is.
    Probe,
}

/// A command that will run `program` in a Unix session of its own. Give the id of
/// the started process to a [`Group`].
///
/// A process keeps its session when it makes a process group, as `timeout` does,
/// and when its parent has ended. One that leaves it does so on purpose, as a
/// server does that puts itself in the background. The session has no terminal,
/// also when the daemon has one, so a password prompt fails instead of waiting for
/// the time limit.
///
/// The purpose changes nothing yet. Every start names it here, so that a limit on
/// one kind of program needs no other place.
pub fn command(program: impl AsRef<OsStr>, _purpose: Purpose) -> Command {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut command = Command::new(program);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` is allowed between fork and exec.
        unsafe {
            command.pre_exec(|| match libc::setsid() {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
    }
    command
}

/// The processes of a program that [`command`] started. Dropping it kills them,
/// also those that the program started itself, while Tokio's `kill_on_drop` and
/// `Child::kill` only reach the program. Without Unix sessions it does nothing.
pub struct Group {
    /// The direct child, whose id is also that of the session and of its first
    /// process group. `None` once it has ended and what is left may go on.
    #[cfg(unix)]
    leader: Option<i32>,
}

impl Group {
    pub fn new(pid: Option<u32>) -> Self {
        #[cfg(not(unix))]
        let _ = pid;
        Self {
            #[cfg(unix)]
            leader: pid.and_then(|pid| i32::try_from(pid).ok()),
        }
    }

    /// Let what is left go on. Call this once the program has been reaped,
    /// because its id can then belong to another process.
    pub fn disarm(&mut self) {
        #[cfg(unix)]
        {
            self.leader = None;
        }
    }

    /// Whether the leader has ended. This does not reap it, so its id stays its
    /// own. Never true without Unix sessions.
    pub fn leader_has_ended(&self) -> bool {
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
                while self.kill_once(Some(&mut spared)) {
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
        for pause in [0, 1, 2, 4, 8, 16, 32, 64] {
            std::thread::sleep(Duration::from_millis(pause));
            if !self.kill_once(None) {
                break;
            }
        }
    }

    /// Kill the processes that the command has at this moment. Returns whether
    /// there were any. If so, look again: a process can start another one until it
    /// has really ended.
    ///
    /// With a list of `spared` processes, pipe filters are added to it and live.
    /// A filter stays one: when its input has ended, GNU awk opens another.
    ///
    /// This must be SIGKILL, and a parent comes before its children: a shell that
    /// outlives its child, or that handles a signal, goes on with the next
    /// command. So does `awk` with `system`, so a filter that has a child is no
    /// filter.
    #[cfg(unix)]
    fn kill_once(&self, spared: Option<&mut Vec<i32>>) -> bool {
        let Some(leader) = self.leader else {
            return false;
        };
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
            // The whole group also has what was started since `members` looked,
            // and is all there is where the system does not list processes.
            targets.push(-leader);
        }
        for target in targets {
            // SAFETY: this call only takes numbers. An id does not belong to
            // another process yet, because the system gives them out in turn.
            unsafe {
                libc::kill(target, libc::SIGKILL);
            }
        }
        !members.is_empty()
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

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
