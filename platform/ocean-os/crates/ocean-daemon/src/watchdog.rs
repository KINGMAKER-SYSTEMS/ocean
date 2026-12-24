//! Ends a daemon that hangs, so that its supervisor starts a new one.
//!
//! A supervisor restarts a daemon that exits. One that runs on but answers
//! nobody stays down until a person notices it. So a task on the runtime answers
//! `/health` once in every round, and a plain thread, which goes on when the
//! runtime is stuck, looks for the answers. The question stays inside the
//! process: over the network, an address that went away would look like a hang.
//!
//! A restart interrupts every running turn, so each doubt speaks against it: a
//! daemon that has not answered yet, a computer that slept or is overloaded, a
//! supervisor that would not start the daemon again, and three restarts within
//! the last hour.

use std::{
    fs::{self, File, OpenOptions},
    future::Future,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    process::Command,
    thread,
    time::{Duration, SystemTime},
};

use anyhow::{anyhow, ensure};
use chrono::{NaiveDateTime, TimeDelta, Utc};
use ocean_runtime::tools::bash::kill_running_commands;
use tokio::sync::mpsc::{self, error::TryRecvError};

use crate::{daemon_log, startup};

/// How long the daemon has for one answer.
const ROUND: Duration = Duration::from_secs(30);
/// This many rounds in a row without an answer are a hang.
const MISSES: u32 = 4;
/// With more load than this on each processor core, an answer may take longer
/// than a round.
const OVERLOAD: f64 = 8.0;
const RESTARTS_PER_HOUR: usize = 3;
/// How many reports stay. They are also the only count of the restarts, so this
/// must not be less than [`RESTARTS_PER_HOUR`].
const KEPT: usize = 5;
const REPORT_NAME: &str = "hang-%Y%m%dT%H%M%SZ.txt";

/// Watches this daemon until its runtime shuts down. `health` is the question
/// that it has to answer.
pub(crate) fn start<F>(health: impl Fn() -> F + Send + 'static)
where
    F: Future + Send + 'static,
{
    if switched_off() || startup::unsupervised() {
        return;
    }
    let started = daemon_log::folder().and_then(|logs| {
        let watchdog = Watchdog {
            round: ROUND,
            logs,
            supervised,
            overloaded,
        };
        let answers = answers(health);
        thread::Builder::new()
            .name("watchdog".into())
            .spawn(move || watchdog.watch(answers))
    });
    match started {
        Ok(_) => tracing::info!("watchdog started"),
        Err(error) => {
            tracing::warn!(%error, "the watchdog did not start, so a hang will not be noticed");
        }
    }
}

fn switched_off() -> bool {
    std::env::var("OCEAN_WATCHDOG").is_ok_and(|value| value.trim().eq_ignore_ascii_case("off"))
}

/// Asks `health` each time the last result was taken: `true` for an answer,
/// `false` if it panicked. The channel closes only when the runtime shuts down.
fn answers<F>(health: impl Fn() -> F + Send + 'static) -> mpsc::Receiver<bool>
where
    F: Future + Send + 'static,
{
    let (answer, answers) = mpsc::channel(1);
    tokio::spawn(async move {
        while let Ok(free) = answer.reserve().await {
            let question = health();
            // A task of its own, so that a panic ends only this question.
            let asked = tokio::spawn(async { drop(question.await) });
            free.send(asked.await.is_ok());
        }
    });
    answers
}

#[derive(Clone)]
struct Watchdog {
    round: Duration,
    /// The folder for the reports.
    logs: PathBuf,
    supervised: fn() -> bool,
    overloaded: fn() -> bool,
}

impl Watchdog {
    fn watch(&self, mut answers: mpsc::Receiver<bool>) {
        let mut misses = None;
        loop {
            let fair = self.wait_a_round();
            let answered = match answers.try_recv() {
                Ok(answered) => answered,
                Err(TryRecvError::Empty) => false,
                Err(TryRecvError::Disconnected) => return,
            };
            misses = missed(misses, answered, fair);
            if misses == Some(MISSES) {
                self.restart(&mut answers);
                misses = Some(0);
            }
        }
    }

    /// Whether the daemon had a fair chance to answer in this round.
    fn wait_a_round(&self) -> bool {
        let start = SystemTime::now();
        thread::sleep(self.round);
        // The time of day goes on while a computer sleeps. The clock behind
        // `thread::sleep` does not.
        start
            .elapsed()
            .is_ok_and(|passed| passed < self.round * 3 / 2)
            && !(self.overloaded)()
    }

    /// Saves a report and ends the process. Returns if the daemon must go on.
    fn restart(&self, answers: &mut mpsc::Receiver<bool>) {
        let watchdog = self.clone();
        let report = self
            .try_to(move || watchdog.new_report())
            .unwrap_or_else(|| Err(anyhow!("its supervisor or the disk does not answer")));
        let reason = match report {
            Ok((path, file)) => {
                self.try_to(move || write_threads(file));
                if matches!(answers.try_recv(), Ok(false) | Err(TryRecvError::Empty)) {
                    self.try_to(move || {
                        tracing::error!(
                            report = %path.display(),
                            "the daemon hangs; it ends now and its supervisor starts a new one"
                        );
                    });
                    self.try_to(kill_running_commands);
                    // SAFETY: always sound. `std::process::exit` cleans up first
                    // and could wait for a thread that hangs.
                    unsafe { libc::_exit(crate::SHUTDOWN_FORCE_EXIT_CODE) }
                }
                anyhow!("it answers again")
            }
            Err(reason) => reason,
        };
        self.try_to(move || tracing::error!(%reason, "the daemon hung, but it is not restarted"));
    }

    /// Does `work`, but waits no longer than a round for it: whatever stopped
    /// the daemon may stop its log, its disk or its supervisor too.
    fn try_to<T: Send + 'static>(&self, work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (done, result) = std::sync::mpsc::channel();
        thread::Builder::new()
            .spawn(move || done.send(work()))
            .ok()?;
        result.recv_timeout(self.round).ok()
    }

    /// Creates the file for a report, which counts as a restart from then on.
    /// The error says why the daemon must not be restarted.
    fn new_report(&self) -> anyhow::Result<(PathBuf, File)> {
        ensure!(
            (self.supervised)(),
            "no supervisor is known to start it again"
        );
        let now = Utc::now();
        let mut earlier = Vec::new();
        for entry in fs::read_dir(&self.logs)? {
            let entry = entry?;
            let name = entry.file_name().into_string().unwrap_or_default();
            if let Ok(time) = NaiveDateTime::parse_from_str(&name, REPORT_NAME) {
                // Once the clock is set back, reports come from the future.
                earlier.push(((now.naive_utc() - time).abs(), entry.path()));
            }
        }
        earlier.sort();
        let recent = earlier
            .iter()
            .take_while(|(age, _)| *age < TimeDelta::hours(1))
            .count();
        ensure!(
            recent < RESTARTS_PER_HOUR,
            "it hung {recent} times within the last hour"
        );

        let path = self.logs.join(now.format(REPORT_NAME).to_string());
        let file = OpenOptions::new()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        for (_, old) in earlier.iter().skip(KEPT - 1) {
            let _ = fs::remove_file(old);
        }
        Ok((path, file))
    }
}

/// The number of fair rounds without an answer since the last one. `None`
/// before the first answer: a daemon that never answered is broken, and
/// starting it again would not help.
fn missed(so_far: Option<u32>, answered: bool, fair: bool) -> Option<u32> {
    if answered {
        return Some(0);
    }
    so_far.map(|misses| if fair { misses + 1 } else { 0 })
}

/// Writes down what every thread is doing.
fn write_threads(mut report: File) -> io::Result<()> {
    let process = std::process::id();
    writeln!(report, "{}, process {process}\n", crate::version_line())?;
    #[cfg(target_os = "macos")]
    Command::new("/usr/bin/sample")
        .arg(process.to_string())
        .args(["1", "-mayDie", "-file", "/dev/stdout"])
        .stdin(std::process::Stdio::null())
        .stdout(report)
        .stderr(std::process::Stdio::null())
        .status()?;
    #[cfg(target_os = "linux")]
    for entry in fs::read_dir("/proc/self/task")? {
        let entry = entry?;
        let read = |name| fs::read_to_string(entry.path().join(name)).unwrap_or_default();
        let status = read("status");
        let state = status
            .lines()
            .find_map(|line| line.strip_prefix("State:"))
            .unwrap_or_default();
        writeln!(
            report,
            "{} {}: {}, in {}",
            entry.file_name().display(),
            read("comm").trim(),
            state.trim(),
            read("wchan")
        )?;
    }
    Ok(())
}

/// Whether a supervisor runs this very process and starts it again when it
/// ends. Its environment variables prove nothing, because children inherit
/// them.
#[cfg(target_os = "macos")]
fn supervised() -> bool {
    startup::print_launchd_job(startup::LAUNCHD_LABEL)
        .is_some_and(|job| launchd_restarts(&job, std::process::id()))
}

#[cfg(target_os = "linux")]
fn supervised() -> bool {
    let groups = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let Some((manager, unit)) = systemd_unit(&groups) else {
        return false;
    };
    Command::new("systemctl")
        .args([manager, "show", "--property=MainPID,Restart", unit])
        .output()
        .is_ok_and(|unit| {
            systemd_restarts(&String::from_utf8_lossy(&unit.stdout), std::process::id())
        })
}

/// Reads the text of `launchctl print`.
#[cfg(any(target_os = "macos", test))]
fn launchd_restarts(job: &str, process: u32) -> bool {
    startup::parse_launchd_pid(job) == Some(process)
        && job
            .lines()
            .filter_map(|line| line.trim().strip_prefix("properties = "))
            .any(|properties| properties.split(" | ").any(|word| word == "keepalive"))
}

/// Finds the systemd service, and which manager runs it, in the text of
/// `/proc/self/cgroup`.
#[cfg(any(target_os = "linux", test))]
fn systemd_unit(groups: &str) -> Option<(&'static str, &str)> {
    groups.lines().find_map(|group| {
        let path = group.splitn(3, ':').nth(2)?;
        let (parents, unit) = path.rsplit_once('/')?;
        let manager = if parents.contains("/user@") {
            "--user"
        } else {
            "--system"
        };
        unit.ends_with(".service").then_some((manager, unit))
    })
}

/// Reads the text of `systemctl show`.
#[cfg(any(target_os = "linux", test))]
fn systemd_restarts(unit: &str, process: u32) -> bool {
    let says = |line: String| unit.lines().any(|said| said == line);
    says(format!("MainPID={process}"))
        && (says("Restart=always".into()) || says("Restart=on-failure".into()))
}

/// Whether so many programs wait for the processor that the daemon may need
/// longer than a round for an answer.
fn overloaded() -> bool {
    let mut load = 0.0;
    // SAFETY: there is room for the one number that is asked for.
    let known = unsafe { libc::getloadavg(&mut load, 1) } == 1;
    let cores = thread::available_parallelism().map_or(1, |cores| cores.get());
    !known || load > OVERLOAD * cores as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::PermissionsExt,
        path::Path,
        process::Stdio,
        sync::atomic::{AtomicBool, Ordering::Relaxed},
    };

    use ocean_runtime::{tools::bash::BashTool, types::AgentTool};
    use serde_json::json;

    const TEST_ROUND: Duration = Duration::from_millis(400);
    /// Set for a test that runs a second time, as a daemon of its own.
    const DAEMON_LOGS: &str = "OCEAN_WATCHDOG_TEST_LOGS";

    fn watchdog(logs: &Path) -> Watchdog {
        Watchdog {
            round: TEST_ROUND,
            logs: logs.to_owned(),
            supervised: || true,
            overloaded: || false,
        }
    }

    /// Runs `test` again in a process that the watchdog may end.
    fn daemon(test: &str, logs: &Path) -> Command {
        let mut daemon = Command::new(std::env::current_exe().unwrap());
        daemon
            .args(["--exact", "--nocapture", "--test-threads=1"])
            .arg(format!("watchdog::tests::{test}"))
            .env(DAEMON_LOGS, logs)
            .stdout(Stdio::null());
        daemon
    }

    /// Runs `work` on the only worker thread of a daemon that is watched.
    fn run_daemon<F: Future + Send + 'static>(
        logs: &Path,
        health: impl Fn() -> F + Send + 'static,
        work: impl Future<Output = ()> + Send + 'static,
    ) {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let answers = answers(health);
            let watchdog = watchdog(logs);
            thread::spawn(move || watchdog.watch(answers));
            tokio::time::sleep(TEST_ROUND * 3 / 2).await;
            tokio::spawn(work).await.unwrap();
            tokio::time::sleep(TEST_ROUND * 2).await;
        });
    }

    fn reports(logs: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(logs)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with("hang-2"))
            .collect();
        names.sort();
        names
    }

    fn report_from(logs: &Path, minutes_ago: i64) -> String {
        let time = Utc::now() - TimeDelta::minutes(minutes_ago);
        let name = time.format(REPORT_NAME).to_string();
        fs::write(logs.join(&name), "").unwrap();
        name
    }

    #[test]
    fn a_blocked_runtime_ends_the_daemon_even_if_its_log_is_blocked_too() {
        // The process id of a command that a turn waits for.
        let command_in = |logs: &Path| {
            let pid = fs::read_to_string(logs.join("command")).ok()?;
            pid.trim().parse::<i32>().ok()
        };
        if let Some(logs) = std::env::var_os(DAEMON_LOGS).map(PathBuf::from) {
            tracing_subscriber::fmt()
                .with_writer(|| -> io::Stdout {
                    loop {
                        thread::park();
                    }
                })
                .init();
            let folder = logs.clone();
            let work = async move {
                let bash = BashTool::for_cwd(folder.clone());
                let command = json!({ "command": "echo $$ > command; exec sleep 120" });
                tokio::spawn(async move { bash.execute("", command).await });
                while command_in(&folder).is_none() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                thread::sleep(Duration::from_secs(120));
            };
            return run_daemon(&logs, || async {}, work);
        }
        let logs = tempfile::tempdir().unwrap();
        let ended = daemon(
            "a_blocked_runtime_ends_the_daemon_even_if_its_log_is_blocked_too",
            logs.path(),
        )
        .status()
        .unwrap();
        assert_eq!(ended.code(), Some(75));
        assert!(!reports(logs.path()).is_empty());
        let command = command_in(logs.path()).unwrap();
        // The system removes it a moment after its parent.
        let gone = || {
            thread::sleep(Duration::from_millis(50));
            // SAFETY: signal 0 is only a question.
            unsafe { libc::kill(command, 0) != 0 }
        };
        assert!((0..100).any(|_| gone()), "its command still runs");
    }

    #[test]
    fn a_health_check_that_panics_after_its_first_answer_ends_the_daemon() {
        if let Some(logs) = std::env::var_os(DAEMON_LOGS) {
            let answered = AtomicBool::new(false);
            let health = move || {
                let broken = answered.swap(true, Relaxed);
                async move { assert!(!broken, "on purpose") }
            };
            let work = async { tokio::time::sleep(Duration::from_secs(120)).await };
            return run_daemon(Path::new(&logs), health, work);
        }
        let logs = tempfile::tempdir().unwrap();
        let ended = daemon(
            "a_health_check_that_panics_after_its_first_answer_ends_the_daemon",
            logs.path(),
        )
        .status()
        .unwrap();
        assert_eq!(ended.code(), Some(75));
        assert!(!reports(logs.path()).is_empty());
    }

    #[test]
    fn a_report_is_private_and_shows_what_each_thread_is_doing() {
        let logs = tempfile::tempdir().unwrap();
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let (run, runs) = std::sync::mpsc::channel();
        let waiting = thread::Builder::new()
            .name("waits-for-test".into())
            .spawn(move || {
                run.send(()).unwrap();
                stopped.recv()
            })
            .unwrap();
        // On Linux a new thread gives itself its name.
        runs.recv().unwrap();
        let (path, file) = watchdog(logs.path()).new_report().unwrap();
        write_threads(file).unwrap();
        drop(stop);
        waiting.join().unwrap().unwrap_err();

        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let text = fs::read_to_string(path).unwrap();
        assert!(text.starts_with(&crate::version_line()), "{text}");
        assert!(text.contains("waits-for-test"), "{text}");
    }

    #[test]
    fn a_computer_that_sleeps_does_not_end_the_daemon() {
        if let Some(logs) = std::env::var_os(DAEMON_LOGS) {
            // Too few misses before and after the sleep, but enough together.
            let work = async {
                thread::sleep(TEST_ROUND * 2);
                // SAFETY: stops this process until the test continues it.
                unsafe { libc::raise(libc::SIGSTOP) };
                thread::sleep(TEST_ROUND * 5 / 2);
            };
            return run_daemon(Path::new(&logs), || async {}, work);
        }
        let logs = tempfile::tempdir().unwrap();
        let mut daemon = daemon(
            "a_computer_that_sleeps_does_not_end_the_daemon",
            logs.path(),
        )
        .spawn()
        .unwrap();
        let process = daemon.id() as libc::pid_t;
        let mut status = 0;
        // SAFETY: waits for, and then continues, the child from above.
        unsafe {
            assert_eq!(
                libc::waitpid(process, &mut status, libc::WUNTRACED),
                process
            );
            assert!(libc::WIFSTOPPED(status));
            thread::sleep(TEST_ROUND * 2);
            assert_eq!(libc::kill(process, libc::SIGCONT), 0);
        }
        assert_eq!(daemon.wait().unwrap().code(), Some(0));
        assert_eq!(reports(logs.path()), [""; 0]);
    }

    #[test]
    fn only_fair_rounds_in_a_row_after_an_answer_count() {
        let after = |rounds: &str| {
            rounds.chars().fold(None, |misses, round| {
                missed(misses, round == 'a', round != 's')
            })
        };
        // An answer, a miss, a round in which the computer slept.
        assert_eq!(after("ammmm"), Some(4));
        assert_eq!(after("ammmsm"), Some(1));
        assert_eq!(after("ammmam"), Some(1));
        assert_eq!(after("mmmmmm"), None);
        assert_eq!(after("smam"), Some(1));
    }

    // If one of these fails, the whole test program ends with code 75.
    #[test]
    fn a_daemon_that_must_go_on_is_not_ended() {
        let logs = tempfile::tempdir().unwrap();
        let (answer, mut answers) = mpsc::channel(1);
        let unsupervised = Watchdog {
            supervised: || false,
            ..watchdog(logs.path())
        };
        unsupervised.restart(&mut answers);
        assert_eq!(reports(logs.path()), [""; 0]);

        let overloaded = Watchdog {
            overloaded: || true,
            ..watchdog(logs.path())
        };
        assert!(!overloaded.wait_a_round());

        let no_folder = watchdog(&logs.path().join("missing"));
        no_folder.restart(&mut answers);

        // The answer comes while the report is written.
        answer.try_send(true).unwrap();
        watchdog(logs.path()).restart(&mut answers);
        assert_eq!(reports(logs.path()).len(), 1);

        report_from(logs.path(), 5);
        report_from(logs.path(), 10);
        watchdog(logs.path()).restart(&mut answers);
        assert_eq!(reports(logs.path()).len(), 3);
    }

    #[test]
    fn at_most_three_restarts_an_hour_and_five_reports() {
        let logs = tempfile::tempdir().unwrap();
        let watchdog = watchdog(logs.path());
        fs::write(logs.path().join("hang-notes.txt"), "").unwrap();
        let old: Vec<_> = [600, 500, 400, 61]
            .map(|minutes| report_from(logs.path(), minutes))
            .into();
        report_from(logs.path(), 59);
        // The clock was set back since.
        report_from(logs.path(), -30);

        let (third, _) = watchdog.new_report().unwrap();
        let left = reports(logs.path());
        assert_eq!(left.len(), KEPT);
        assert!(!left.contains(&old[0]) && !left.contains(&old[1]));
        assert!(left.contains(&old[2]) && third.exists());
        assert!(logs.path().join("hang-notes.txt").exists());

        let refused = watchdog.new_report().unwrap_err().to_string();
        assert_eq!(refused, "it hung 3 times within the last hour");
        assert_eq!(reports(logs.path()), left);
    }

    #[test]
    fn launchd_must_run_this_process_and_keep_it_alive() {
        let job = "gui/501/a.job = {\n\tstate = running\n\n\tprogram = /bin/a\n\tpid = 42\n\n\tproperties = keepalive | runatload\n}\n";
        assert!(launchd_restarts(job, 42));
        assert!(!launchd_restarts(job, 43));
        assert!(!launchd_restarts(&job.replace("keepalive | ", ""), 42));
        assert!(!launchd_restarts(&job.replace("\tpid = 42\n", ""), 42));
    }

    #[test]
    fn systemd_must_run_this_process_and_start_it_again() {
        let user = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/a.service\n";
        assert_eq!(systemd_unit(user), Some(("--user", "a.service")));
        let system = "2:cpu:/\n1:name=systemd:/system.slice/a.service\n";
        assert_eq!(systemd_unit(system), Some(("--system", "a.service")));
        let terminal = "0::/user.slice/user-1000.slice/session-3.scope\n";
        assert_eq!(systemd_unit(terminal), None);

        assert!(systemd_restarts("MainPID=42\nRestart=always\n", 42));
        assert!(systemd_restarts("Restart=on-failure\nMainPID=42\n", 42));
        assert!(!systemd_restarts("MainPID=42\nRestart=always\n", 4));
        assert!(!systemd_restarts("MainPID=42\nRestart=no\n", 42));
        assert!(!systemd_restarts("", 42));
    }
}
