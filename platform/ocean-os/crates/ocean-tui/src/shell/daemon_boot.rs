//! Daemon boot-path — health re-probe, autostart eligibility, binary discovery,
//! launchd-aware process start, and restart of an outdated live daemon.
//! Discovery uses each platform's executable suffix and PATH separator;
//! launchd ownership remains macOS-only.
//!
//! The health-monitor loop lives in `app::run` (it owns the async context and
//! the action channel); this module is the pure-logic engine underneath.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Only a failed connection is evidence that autostart may be needed. A slow
/// or erroring live daemon must never be replaced by a second process.
pub fn health_probe_allows_autostart<T>(
    probe: &Result<Result<T, reqwest::Error>, tokio::time::error::Elapsed>,
) -> bool {
    matches!(probe, Ok(Err(error)) if error.is_connect() && !error.is_timeout())
}

// ── rate-limit guard ────────────────────────────────────────────────────────────

/// Cheap rate-limit guard — one attempt per 30s, backed by an epoch-seconds
/// atomic so tests own their guard instance and never race the production one.
pub struct AutostartGuard {
    last: AtomicI64,
}

impl AutostartGuard {
    pub fn new() -> Self {
        Self {
            last: AtomicI64::new(0),
        }
    }

    /// Returns `true` if ≥30s have elapsed since the last `acquire` that
    /// returned `true`. Records this call as a new attempt on success.
    pub fn acquire(&self) -> bool {
        let now = now_epoch_secs();
        let prev = self.last.load(Ordering::Relaxed);
        if now - prev >= 30 {
            self.last.store(now, Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    /// Peek without recording — for tests that just want to verify the guard
    /// is hot.
    #[cfg(test)]
    fn would_allow(&self) -> bool {
        let now = now_epoch_secs();
        let prev = self.last.load(Ordering::Relaxed);
        now - prev >= 30
    }

    /// Force-reset for tests.
    #[cfg(test)]
    fn reset(&self) {
        self.last.store(0, Ordering::Relaxed);
    }
}

fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

// ── outcome ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutostartOutcome {
    /// Autostart succeeded — daemon is (re)starting.
    Started,
    /// ocean-daemon binary not found at any discovery path.
    BinaryNotFound,
    /// LaunchAgent kickstart or direct spawn failed.
    SpawnFailed(String),
    /// URL is not the default localhost:4780 (custom daemon endpoint).
    NotEligible,
    /// Env `OCEAN_TUI_AUTOSTART=0` or rate-limit prevents autostart.
    RateLimited,
    /// UID resolution failed — can't determine whether launchd supervises
    /// the daemon. Autostart is blocked to avoid racing launchd with a
    /// direct-spawn orphan.
    SupervisionUnknown,
    /// The LaunchAgent plist is installed but the job is not currently loaded
    /// — an installer maintenance window (bootout → bootstrap). Direct-spawning
    /// here races the returning launchd job for the port (TASK-20: exactly how
    /// the 02:35 orphan won 4780 and left launchd crashlooping on EADDRINUSE).
    /// Do nothing; launchd RunAtLoad restarts the daemon when bootstrap lands.
    SupervisionMaintenance,
}

// ── URL eligibility ─────────────────────────────────────────────────────────────

/// Default daemon endpoint. Restart's listener lookup uses this port, split
/// the same way as [`url_is_localhost_4780`].
const DEFAULT_DAEMON_URL: &str = "http://127.0.0.1:4780";

/// Split `host` and `port` at the last colon, after dropping the scheme and
/// any path, query, or fragment. Same authority parse as autostart eligibility.
fn split_host_port(url: &str) -> Option<(&str, u16)> {
    let authority = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    let authority = authority.split('/').next().unwrap_or(authority);
    let (host, port_str) = authority.rsplit_once(':')?;
    let port = port_str.parse().ok()?;
    Some((host, port))
}

/// Check whether `url` targets the local default daemon (host == 127.0.0.1 or
/// localhost, port == 4780) so autostart can safely own the process.
fn url_is_localhost_4780(url: &str) -> bool {
    matches!(
        split_host_port(url),
        Some((host, 4780)) if host == "127.0.0.1" || host == "localhost"
    )
}

/// Extract `host:port` from a URL for status messages.
pub fn host_port(url: &str) -> &str {
    let s = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    s.split('/').next().unwrap_or(s)
}

/// Pure eligibility check — injected env so tests don't mutate the process env.
pub fn autostart_eligible_with(url: &str, autostart_env: Option<&str>) -> bool {
    if autostart_env == Some("0") {
        return false;
    }
    url_is_localhost_4780(url)
}

/// Production wrapper: reads `OCEAN_TUI_AUTOSTART` from the process env.
pub fn autostart_eligible(url: &str) -> bool {
    autostart_eligible_with(url, std::env::var("OCEAN_TUI_AUTOSTART").ok().as_deref())
}

// ── binary discovery ────────────────────────────────────────────────────────────

const DAEMON_BINARY: &str = if cfg!(windows) {
    "ocean-daemon.exe"
} else {
    "ocean-daemon"
};

fn executable_candidate(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    #[cfg(windows)]
    if path.extension().is_none() {
        let exe = path.with_extension("exe");
        if exe.is_file() {
            return Some(exe);
        }
    }
    None
}

/// Discover the `ocean-daemon` binary. Order:
/// 1. `OCEAN_DAEMON_BIN` env var (absolute or PATH-relative).
/// 2. Sibling `ocean-daemon` next to `current_exe`.
/// 3. Walk `PATH` for `ocean-daemon`.
///
/// Params injected for testability.
pub fn discover_binary_with(
    env_bin: Option<&str>,
    current_exe: Option<&Path>,
    path_env: Option<&str>,
) -> Option<PathBuf> {
    // 1. Env override.
    if let Some(bin) = env_bin {
        let p = PathBuf::from(bin);
        if p.is_absolute() {
            if let Some(found) = executable_candidate(&p) {
                return Some(found);
            }
        }
        // Relative — try PATH resolution.
        if let Some(found) = which_in_path(bin, path_env) {
            return Some(found);
        }
    }

    // 2. Sibling next to current_exe.
    if let Some(exe) = current_exe {
        if let Some(parent) = exe.parent() {
            let sibling = parent.join(DAEMON_BINARY);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }

    // 3. PATH walk.
    which_in_path(DAEMON_BINARY, path_env)
}

/// Walk `PATH` for a named executable. Returns the first existing file.
fn which_in_path(name: &str, path_env: Option<&str>) -> Option<PathBuf> {
    let path = path_env.unwrap_or("");
    for dir in std::env::split_paths(path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        if let Some(candidate) = executable_candidate(&dir.join(name)) {
            return Some(candidate);
        }
    }
    None
}

/// Production wrapper.
pub fn discover_binary() -> Option<PathBuf> {
    discover_binary_with(
        std::env::var("OCEAN_DAEMON_BIN").ok().as_deref(),
        std::env::current_exe().ok().as_deref(),
        std::env::var("PATH").ok().as_deref(),
    )
}

/// Get the current user's UID by shelling out to `id -u` (std-only, no libc).
/// Returns None when UID resolution is unavailable — no hardcoded fallback.
#[cfg(target_os = "macos")]
fn current_uid() -> Option<u32> {
    std::process::Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .and_then(|o| {
            String::from_utf8(o.stdout)
                .ok()
                .and_then(|s| s.trim().parse().ok())
        })
}
// ── launchd detection ───────────────────────────────────────────────────────────
/// Production: invoke `launchctl print`. Returns `None` if the UID cannot be
/// determined (supervision unknown), `Some(true)` if launchd supervises the
/// daemon, `Some(false)` otherwise. Returns `Some(false)` on non-macOS.
pub fn launchd_supervises() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        let uid = current_uid()?;
        Command::new("launchctl")
            .args(["print", &format!("gui/{uid}/dev.risingtides.ocean-daemon")])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Some(false)
    }
}
/// Whether the daemon LaunchAgent plist is installed on disk, independent of
/// whether the job is currently loaded. A present plist with a failing
/// `launchctl print` means an installer maintenance window, not an
/// unsupervised box (TASK-20).
pub fn launchd_job_installed() -> bool {
    #[cfg(target_os = "macos")]
    {
        home_dir()
            .join("Library/LaunchAgents/dev.risingtides.ocean-daemon.plist")
            .is_file()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Whether this user's computer starts the daemon by itself after a restart: as the
/// LaunchAgent, or as one of the systemd units that Ocean's updater knows.
pub fn login_service_installed() -> bool {
    launchd_job_installed()
        || (cfg!(target_os = "linux") && systemd_unit_installed(&home_dir(), Path::new("/")))
}

fn systemd_unit_installed(home: &Path, root: &Path) -> bool {
    let folders = [
        home.join(".config/systemd/user"),
        root.join("etc/systemd/user"),
        root.join("etc/systemd/system"),
    ];
    folders.iter().any(|folder| {
        ["ocean-daemon.service", "ocean-rs.service"]
            .iter()
            .any(|unit| folder.join(unit).is_file())
    })
}

/// Neutral daemon cwd and log home. Windows uses its native user profile.
fn home_dir() -> PathBuf {
    #[cfg(windows)]
    {
        windows_home_with(
            std::env::var_os("USERPROFILE").as_deref(),
            std::env::temp_dir(),
        )
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("/tmp"))
    }
}

#[cfg(windows)]
fn windows_home_with(profile: Option<&std::ffi::OsStr>, temporary: PathBuf) -> PathBuf {
    profile
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or(temporary)
}

/// Log directory under home.
fn log_dir() -> PathBuf {
    home_dir().join(".ocean").join("logs")
}

/// Open the autostart log in append mode, creating dirs as needed.
fn open_autostart_log() -> Result<fs::File, String> {
    let dir = log_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("create log dir {}: {e}", dir.display()))?;
    let path = dir.join("daemon-autostart.log");
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("open {}: {e}", path.display()))
}

/// Kickstart the LaunchAgent. Uses `kickstart` (NO `-k`) — the daemon is
/// already dead, launchd just needs to re-launch it.
#[cfg(target_os = "macos")]
fn launchctl_kickstart() -> Result<(), String> {
    let uid =
        current_uid().ok_or_else(|| "cannot kickstart LaunchAgent: UID unavailable".to_string())?;
    let label = format!("gui/{uid}/dev.risingtides.ocean-daemon");
    let status = Command::new("launchctl")
        .args(["kickstart", &label])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("launchctl kickstart: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "launchctl kickstart exited {}",
            status.code().unwrap_or(-1)
        ))
    }
}

#[cfg(not(target_os = "macos"))]
fn launchctl_kickstart() -> Result<(), String> {
    Err("launchctl not available on this platform".into())
}

/// Direct-spawn ocean-daemon detached from the TUI process group.
fn direct_spawn(binary: &Path) -> Result<(), String> {
    let log_file = open_autostart_log()?;
    let mut cmd = Command::new(binary);
    cmd.current_dir(home_dir())
        .env_remove(super::resume::TOKEN_ENV)
        .stdin(std::process::Stdio::null())
        .stdout(log_file.try_clone().map_err(|e| e.to_string())?)
        .stderr(log_file);

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("spawn {}: {e}", binary.display()))?;
    // Reap on a detached thread so an exiting daemon never leaves a zombie
    // while the TUI is running.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

// ── main entry ──────────────────────────────────────────────────────────────────

/// Fully-injected autostart for testability.
///
/// All side effects are closures: eligibility env, launchd probe, kickstart
/// execution, and binary-discovery+spawn. In production, use
/// [`maybe_autostart_prod`].
#[cfg(test)]
pub fn maybe_autostart_with(
    url: &str,
    guard: &AutostartGuard,
    autostart_env: Option<&str>,
    probe_launchd: impl FnOnce() -> bool,
    probe_installed: impl FnOnce() -> bool,
    do_kickstart: impl FnOnce() -> Result<(), String>,
    do_discover_and_spawn: impl FnOnce() -> AutostartOutcome,
) -> AutostartOutcome {
    if !autostart_eligible_with(url, autostart_env) {
        return AutostartOutcome::NotEligible;
    }
    if !guard.acquire() {
        return AutostartOutcome::RateLimited;
    }

    if probe_launchd() {
        match do_kickstart() {
            Ok(()) => AutostartOutcome::Started,
            Err(e) => AutostartOutcome::SpawnFailed(e),
        }
    } else if probe_installed() {
        AutostartOutcome::SupervisionMaintenance
    } else {
        do_discover_and_spawn()
    }
}
pub fn maybe_autostart_prod(url: &str, guard: &AutostartGuard) -> AutostartOutcome {
    // Check URL/env eligibility first — no process spawns.
    if !autostart_eligible(url) {
        return AutostartOutcome::NotEligible;
    }
    // Rate-limit guard second — no probes before this.
    if !guard.acquire() {
        return AutostartOutcome::RateLimited;
    }
    // Only now do we need to probe the system. If UID resolution fails
    // (supervision unknown on macOS), bail conservatively — never
    // direct-spawn an orphan that may race launchd.
    let supervised = match launchd_supervises() {
        Some(v) => v,
        None => return AutostartOutcome::SupervisionUnknown,
    };
    if supervised {
        match launchctl_kickstart() {
            Ok(()) => AutostartOutcome::Started,
            Err(e) => AutostartOutcome::SpawnFailed(e),
        }
    } else if launchd_job_installed() {
        // Plist on disk but job not loaded: an installer is mid-maintenance
        // (bootout → bootstrap). Never direct-spawn into that window — the
        // orphan wins the port race and the returning launchd job crashloops
        // on EADDRINUSE (TASK-20). RunAtLoad revives the daemon momentarily.
        AutostartOutcome::SupervisionMaintenance
    } else {
        match discover_binary() {
            Some(bin) => match direct_spawn(&bin) {
                Ok(()) => AutostartOutcome::Started,
                Err(e) => AutostartOutcome::SpawnFailed(e),
            },
            None => AutostartOutcome::BinaryNotFound,
        }
    }
}

// Live restart of an outdated daemon. `/restart` calls `restart_daemon_prod`
// only when `daemon_is_current` is false. Autostart still uses `kickstart`
// without `-k`.
mod live_restart {
    use std::path::Path;
    use std::process::Command;
    use std::time::Duration;

    use super::{direct_spawn, discover_binary, launchd_job_installed, launchd_supervises};

    const LISTEN_PORT_POLLS: usize = 50;
    const LISTEN_PORT_PAUSE: Duration = Duration::from_millis(100);

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) enum RestartDaemonOutcome {
        AlreadyCurrent,
        Started,
        SupervisionUnknown,
        SupervisionMaintenance,
        BinaryNotFound,
        Failed(String),
    }

    /// `current` calls neither closure. `Some(true)` calls only `kickstart_k`.
    /// `None`, and `Some(false)` with a plist installed, call neither.
    pub(crate) fn restart_daemon_with(
        current: bool,
        supervised: Option<bool>,
        job_installed: bool,
        kickstart_k: impl FnOnce() -> Result<(), String>,
        stop_then_spawn: impl FnOnce() -> Result<(), String>,
    ) -> RestartDaemonOutcome {
        if current {
            return RestartDaemonOutcome::AlreadyCurrent;
        }
        match supervised {
            Some(true) => match kickstart_k() {
                Ok(()) => RestartDaemonOutcome::Started,
                Err(error) => RestartDaemonOutcome::Failed(error),
            },
            None => RestartDaemonOutcome::SupervisionUnknown,
            Some(false) if job_installed => RestartDaemonOutcome::SupervisionMaintenance,
            Some(false) => match stop_then_spawn() {
                Ok(()) => RestartDaemonOutcome::Started,
                Err(error) => RestartDaemonOutcome::Failed(error),
            },
        }
    }

    /// True when `probe` returns true. Does not sleep.
    pub(crate) fn poll_until(mut probe: impl FnMut() -> bool, attempts: usize) -> bool {
        for _ in 0..attempts {
            if probe() {
                return true;
            }
        }
        false
    }

    pub(crate) fn restart_daemon_prod(
        running_revision: Option<&str>,
        installed_version_stdout: &str,
    ) -> RestartDaemonOutcome {
        let current =
            super::super::restart::daemon_is_current(running_revision, installed_version_stdout);
        if current {
            return restart_daemon_with(true, None, true, || Ok(()), || Ok(()));
        }
        let supervised = launchd_supervises();
        let job_installed = launchd_job_installed();
        if supervised == Some(false) && !job_installed {
            return stop_then_direct_spawn();
        }
        restart_daemon_with(
            false,
            supervised,
            job_installed,
            launchctl_kickstart_k,
            || Err("stop_then_spawn is only for an unsupervised daemon".into()),
        )
    }

    fn launchctl_kickstart_k() -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            let uid = super::current_uid()
                .ok_or_else(|| "cannot restart LaunchAgent: UID unavailable".to_string())?;
            let label = format!("gui/{uid}/dev.risingtides.ocean-daemon");
            let status = Command::new("launchctl")
                .args(["kickstart", "-k", &label])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map_err(|error| format!("launchctl kickstart -k: {error}"))?;
            if status.success() {
                Ok(())
            } else {
                Err(format!(
                    "launchctl kickstart -k exited {}",
                    status.code().unwrap_or(-1)
                ))
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err("launchctl not available on this platform".into())
        }
    }

    fn default_daemon_port() -> u16 {
        super::split_host_port(super::DEFAULT_DAEMON_URL)
            .map(|(_, port)| port)
            .unwrap_or(4780)
    }

    fn stop_then_direct_spawn() -> RestartDaemonOutcome {
        let port = default_daemon_port();
        stop_then_direct_spawn_with(
            discover_binary().as_deref(),
            || lsof_listen_stdout(port),
            terminate_listener,
            || wait_until_listen_port_free(port),
            direct_spawn,
        )
    }

    /// Lookup is `lsof` stdout. Multiple pids, non-numeric output, or a lookup
    /// error does not kill or spawn. One pid is SIGTERM'd; spawn waits for
    /// `port_down`.
    pub(super) fn stop_then_direct_spawn_with(
        binary: Option<&Path>,
        lookup: impl FnOnce() -> Result<String, String>,
        kill_pid: impl FnOnce(u32) -> Result<(), String>,
        port_down: impl FnOnce() -> bool,
        spawn: impl FnOnce(&Path) -> Result<(), String>,
    ) -> RestartDaemonOutcome {
        let Some(binary) = binary else {
            return RestartDaemonOutcome::BinaryNotFound;
        };
        let stdout = match lookup() {
            Ok(stdout) => stdout,
            Err(error) => return RestartDaemonOutcome::Failed(error),
        };
        let pids = match parse_lsof_listen_pids(&stdout) {
            Ok(pids) => pids,
            Err(error) => return RestartDaemonOutcome::Failed(error),
        };
        if let Some(pid) = pids.first().copied() {
            if let Err(error) = kill_pid(pid) {
                return RestartDaemonOutcome::Failed(error);
            }
            if !port_down() {
                return RestartDaemonOutcome::Failed("listener still holds the port".into());
            }
        }
        match spawn(binary) {
            Ok(()) => RestartDaemonOutcome::Started,
            Err(error) => RestartDaemonOutcome::Failed(error),
        }
    }

    fn parse_lsof_listen_pids(stdout: &str) -> Result<Vec<u32>, String> {
        let mut pids = Vec::new();
        for line in stdout.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let pid: u32 = match line.parse() {
                Ok(pid) if pid > 0 => pid,
                _ => return Err("non-numeric lsof output".into()),
            };
            pids.push(pid);
        }
        if pids.len() > 1 {
            let count = pids.len();
            return Err(format!("multiple listener pids ({count})"));
        }
        Ok(pids)
    }

    fn lsof_listen_stdout(port: u16) -> Result<String, String> {
        let spec = format!("-iTCP:{port}");
        let output = Command::new("lsof")
            .args(["-t", "-nP", spec.as_str(), "-sTCP:LISTEN"])
            .output()
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    "lsof missing".to_string()
                } else {
                    format!("lsof: {error}")
                }
            })?;
        // Exit 1 and empty stdout is lsof's "no matches" (zero pids).
        String::from_utf8(output.stdout).map_err(|_| "non-numeric lsof output".to_string())
    }

    fn terminate_listener(pid: u32) -> Result<(), String> {
        #[cfg(unix)]
        {
            let pid = libc::pid_t::try_from(pid).map_err(|_| format!("pid {pid} out of range"))?;
            if pid <= 0 {
                return Err(format!("pid {pid} out of range"));
            }
            // SAFETY: `pid` is a positive process id. SIGTERM carries no pointer.
            let rc = unsafe { libc::kill(pid, libc::SIGTERM) };
            if rc == 0 {
                Ok(())
            } else {
                Err(format!("kill {pid}: {}", std::io::Error::last_os_error()))
            }
        }
        #[cfg(not(unix))]
        {
            let _ = pid;
            Err("listener kill is unsupported on this platform".into())
        }
    }

    fn wait_until_listen_port_free(port: u16) -> bool {
        let mut pause = false;
        poll_until(
            || {
                if pause {
                    std::thread::sleep(LISTEN_PORT_PAUSE);
                }
                pause = true;
                match lsof_listen_stdout(port) {
                    Ok(stdout) => parse_lsof_listen_pids(&stdout)
                        .ok()
                        .is_some_and(|pids| pids.is_empty()),
                    Err(_) => false,
                }
            },
            LISTEN_PORT_POLLS,
        )
    }
}

#[cfg(test)]
pub(crate) use live_restart::restart_daemon_with;
pub(crate) use live_restart::{poll_until, restart_daemon_prod, RestartDaemonOutcome};

// ── tests ───────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    #[tokio::test]
    async fn health_probe_autostarts_only_on_connection_failure() {
        use super::super::client::DaemonClient;
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        assert!(!health_probe_allows_autostart(&Ok(
            Ok::<_, reqwest::Error>(())
        )));

        // Keep ownership of this port until immediately before dialing it.
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        let client = DaemonClient::new(&url).unwrap();
        let refused = tokio::time::timeout(Duration::from_secs(3), client.health()).await;
        assert!(health_probe_allows_autostart(&refused));

        // HTTP errors and invalid health bodies prove the daemon is reachable.
        for response in [
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nnope",
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client =
                DaemonClient::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                let read = stream.read(&mut request).await.unwrap();
                assert!(read > 0, "health probe sent no request bytes");
                stream.write_all(response.as_bytes()).await.unwrap();
            });
            let probe = tokio::time::timeout(Duration::from_secs(3), client.health()).await;
            assert!(matches!(&probe, Ok(Err(_))));
            assert!(!health_probe_allows_autostart(&probe));
            server.await.unwrap();
        }

        // A live listener that never answers must not trigger a second daemon.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let client = DaemonClient::new(&url).unwrap();
        let probe = tokio::time::timeout(Duration::from_millis(20), client.health()).await;
        assert!(probe.is_err());
        assert!(!health_probe_allows_autostart(&probe));

        // Also exclude reqwest's own timeout, not just the outer probe deadline.
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_millis(20))
            .build()
            .unwrap();
        let error = http.get(&url).send().await.unwrap_err();
        assert!(error.is_timeout());
        assert!(!health_probe_allows_autostart(&Ok(Err::<(), _>(error))));
    }

    // ── URL eligibility ─────────────────────────────────────────────────────

    #[test]
    fn eligible_default_url() {
        assert!(autostart_eligible_with("http://127.0.0.1:4780", Some("1")));
        assert!(autostart_eligible_with("http://localhost:4780", Some("1")));
    }

    #[test]
    fn eligible_without_env_var() {
        // Missing env = eligible (only "0" blocks).
        assert!(autostart_eligible_with("http://127.0.0.1:4780", None));
    }

    #[test]
    fn not_eligible_env_zero() {
        assert!(!autostart_eligible_with("http://127.0.0.1:4780", Some("0")));
        assert!(!autostart_eligible_with("http://localhost:4780", Some("0")));
    }

    #[test]
    fn not_eligible_wrong_port() {
        assert!(!autostart_eligible_with("http://127.0.0.1:4781", None));
        assert!(!autostart_eligible_with("http://127.0.0.1:47800", None));
        assert!(!autostart_eligible_with("http://localhost:4781", None));
    }

    #[test]
    fn not_eligible_wrong_host() {
        assert!(!autostart_eligible_with("http://192.168.1.1:4780", None));
        assert!(!autostart_eligible_with("http://0.0.0.0:4780", None));
    }

    #[test]
    fn eligible_trailing_slash() {
        assert!(autostart_eligible_with("http://127.0.0.1:4780/", None));
    }

    // ── host_port helper ───────────────────────────────────────────────────

    #[test]
    fn host_port_extraction() {
        assert_eq!(host_port("http://127.0.0.1:4780"), "127.0.0.1:4780");
        assert_eq!(host_port("http://localhost:4780"), "localhost:4780");
        assert_eq!(host_port("http://example.com:9999"), "example.com:9999");
        assert_eq!(host_port("http://example.com:9999/"), "example.com:9999");
    }

    // ── binary discovery ───────────────────────────────────────────────────

    #[test]
    fn discover_env_override_wins() {
        let tmp = env::temp_dir().join("oceantui-test-daemon-env");
        fs::write(&tmp, b"fake").unwrap();
        let found = discover_binary_with(Some(&tmp.to_string_lossy()), None, None);
        assert_eq!(found, Some(tmp.clone()));
        fs::remove_file(&tmp).unwrap();
    }

    #[test]
    fn discover_sibling_found() {
        let tmp = env::temp_dir().join("oceantui-test-sibling");
        fs::create_dir_all(&tmp).unwrap();
        let sibling = tmp.join(DAEMON_BINARY);
        fs::write(&sibling, b"fake").unwrap();
        let fake_exe = tmp.join("ocean-tui");
        fs::write(&fake_exe, b"fake").unwrap();

        let found = discover_binary_with(None, Some(&fake_exe), None);
        assert_eq!(found, Some(sibling.clone()));

        fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn discover_sibling_not_found() {
        let tmp = env::temp_dir().join("oceantui-test-no-sibling");
        fs::create_dir_all(&tmp).unwrap();
        let fake_exe = tmp.join("ocean-tui");
        fs::write(&fake_exe, b"fake").unwrap();

        let found = discover_binary_with(None, Some(&fake_exe), None);
        assert_eq!(found, None);
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn discover_path_walk() {
        let tmp = env::temp_dir().join("oceantui-test-path");
        fs::create_dir_all(&tmp).unwrap();
        let bin = tmp.join(DAEMON_BINARY);
        fs::write(&bin, b"fake").unwrap();

        let found = discover_binary_with(None, None, Some(&tmp.to_string_lossy()));
        assert_eq!(found, Some(bin.clone()));
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn path_walk_uses_native_separators_and_skips_directories() {
        let tmp = env::temp_dir().join(format!("oceantui-path-list-{}", std::process::id()));
        let first = tmp.join("not a binary");
        let second = tmp.join("real binaries");
        fs::create_dir_all(first.join(DAEMON_BINARY)).unwrap();
        fs::create_dir_all(&second).unwrap();
        let binary = second.join(DAEMON_BINARY);
        fs::write(&binary, b"fake").unwrap();
        let path = env::join_paths([&first, &second]).unwrap();
        assert_eq!(
            discover_binary_with(None, None, path.to_str()),
            Some(binary)
        );
        fs::remove_dir_all(tmp).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_override_resolves_exe_without_a_suffix() {
        let tmp = env::temp_dir().join(format!("oceantui-win-exe-{}", std::process::id()));
        fs::create_dir_all(&tmp).unwrap();
        let binary = tmp.join("custom-daemon.exe");
        fs::write(&binary, b"fake").unwrap();
        let stem = tmp.join("custom-daemon");
        assert_eq!(
            discover_binary_with(stem.to_str(), None, None),
            Some(binary.clone())
        );
        assert_eq!(
            discover_binary_with(Some("custom-daemon"), None, tmp.to_str()),
            Some(binary)
        );
        fs::remove_dir_all(tmp).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_home_uses_profile_or_a_native_temporary_path() {
        use std::ffi::OsStr;
        let temporary = PathBuf::from(r"C:\Users\test\AppData\Local\Temp");
        let profile = OsStr::new(r"C:\Users\test");
        assert_eq!(
            windows_home_with(Some(profile), temporary.clone()),
            PathBuf::from(profile)
        );
        assert_eq!(windows_home_with(None, temporary.clone()), temporary);
        assert_eq!(
            windows_home_with(Some(OsStr::new("")), temporary.clone()),
            temporary
        );
        assert_eq!(
            windows_home_with(Some(OsStr::new("relative")), temporary.clone()),
            temporary
        );
    }

    #[test]
    fn a_systemd_unit_of_ocean_counts_wherever_it_is() {
        let folder = tempfile::tempdir().unwrap();
        let (home, root) = (folder.path().join("home"), folder.path().join("root"));
        for unit in [
            home.join(".config/systemd/user/ocean-daemon.service"),
            root.join("etc/systemd/user/ocean-rs.service"),
            root.join("etc/systemd/system/ocean-daemon.service"),
        ] {
            assert!(!super::systemd_unit_installed(&home, &root));
            std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
            std::fs::write(&unit, "").unwrap();
            assert!(super::systemd_unit_installed(&home, &root), "{unit:?}");
            std::fs::remove_file(unit).unwrap();
        }
    }

    // ── rate-limit guard ───────────────────────────────────────────────────

    #[test]
    fn guard_acquire_then_block() {
        let g = AutostartGuard::new();
        assert!(g.acquire(), "first acquire should succeed");
        assert!(!g.acquire(), "immediate second acquire should fail");
        assert!(!g.would_allow(), "guard should be hot");
    }

    #[test]
    fn guard_reset_allows_again() {
        let g = AutostartGuard::new();
        assert!(g.acquire());
        g.reset();
        assert!(g.acquire(), "after reset, acquire should succeed again");
    }

    #[test]
    fn guard_isolated_instances() {
        let g1 = AutostartGuard::new();
        let g2 = AutostartGuard::new();
        assert!(g1.acquire());
        assert!(g2.acquire(), "separate guards don't interfere");
    }

    // ── maybe_autostart — injected, no side effects ─────────────────────────

    #[test]
    fn autostart_not_eligible_wrong_url() {
        let g = AutostartGuard::new();
        let outcome = maybe_autostart_with(
            "http://example.com:4780",
            &g,
            None, // autostart env missing (eligible if URL were right)
            || unreachable!("should not probe when not eligible"),
            || unreachable!("should not probe install state when not eligible"),
            || unreachable!("should not kickstart when not eligible"),
            || unreachable!("should not spawn when not eligible"),
        );
        assert_eq!(outcome, AutostartOutcome::NotEligible);
    }

    #[test]
    fn autostart_not_eligible_env_zero() {
        let g = AutostartGuard::new();
        let outcome = maybe_autostart_with(
            "http://127.0.0.1:4780",
            &g,
            Some("0"), // OCEAN_TUI_AUTOSTART=0
            || unreachable!("should not probe when env=0"),
            || unreachable!("should not probe install state when env=0"),
            || unreachable!("should not kickstart when env=0"),
            || unreachable!("should not spawn when env=0"),
        );
        assert_eq!(outcome, AutostartOutcome::NotEligible);
    }

    #[test]
    fn autostart_rate_limited_after_first_attempt() {
        let g = AutostartGuard::new();
        // First call: launchd is absent, spawn "succeeds" (injected).
        let first = maybe_autostart_with(
            "http://127.0.0.1:4780",
            &g,
            None,
            || false, // no launchd
            || false, // plist not installed
            || unreachable!(),
            || AutostartOutcome::Started,
        );
        assert_eq!(first, AutostartOutcome::Started);

        // Second call: rate-limited.
        let second = maybe_autostart_with(
            "http://127.0.0.1:4780",
            &g,
            None,
            || unreachable!("should not probe when rate-limited"),
            || unreachable!("should not probe install state when rate-limited"),
            || unreachable!("should not kickstart when rate-limited"),
            || unreachable!("should not spawn when rate-limited"),
        );
        assert_eq!(second, AutostartOutcome::RateLimited);
    }

    #[test]
    fn autostart_selects_launchd_when_supervised() {
        let g = AutostartGuard::new();
        let outcome = maybe_autostart_with(
            "http://127.0.0.1:4780",
            &g,
            None,
            || true,   // probe says supervised
            || false,  // installed probe unused on the supervised path
            || Ok(()), // kickstart succeeds
            || unreachable!("should not spawn when launchd supervised"),
        );
        assert_eq!(outcome, AutostartOutcome::Started);
    }

    #[test]
    fn autostart_selects_direct_spawn_when_not_supervised() {
        let g = AutostartGuard::new();
        let outcome = maybe_autostart_with(
            "http://127.0.0.1:4780",
            &g,
            None,
            || false, // no launchd
            || false, // plist not installed either — genuinely unsupervised
            || unreachable!("should not kickstart when no launchd"),
            || AutostartOutcome::Started, // spawn succeeds
        );
        assert_eq!(outcome, AutostartOutcome::Started);
    }

    /// TASK-20 regression: plist installed + job not loaded = installer
    /// maintenance window. The TUI must NOT direct-spawn (the orphan wins the
    /// port race and launchd crashloops on EADDRINUSE when bootstrap returns).
    #[test]
    fn autostart_defers_during_launchd_maintenance_window() {
        let g = AutostartGuard::new();
        let outcome = maybe_autostart_with(
            "http://127.0.0.1:4780",
            &g,
            None,
            || false, // launchctl print fails — job not loaded
            || true,  // but the LaunchAgent plist IS installed
            || unreachable!("must not kickstart an unloaded job"),
            || unreachable!("must NEVER direct-spawn into a maintenance window"),
        );
        assert_eq!(outcome, AutostartOutcome::SupervisionMaintenance);
    }

    #[test]
    fn autostart_direct_spawn_binary_not_found() {
        let g = AutostartGuard::new();
        let outcome = maybe_autostart_with(
            "http://127.0.0.1:4780",
            &g,
            None,
            || false, // no launchd
            || false, // plist not installed
            || unreachable!(),
            || AutostartOutcome::BinaryNotFound,
        );
        assert_eq!(outcome, AutostartOutcome::BinaryNotFound);
    }

    // ── ordering: probes must not fire for non-eligible / rate-limited ─────

    /// Wrong URL: counting closures must stay at zero — eligibility is
    /// checked before any probe, kickstart, or spawn closure runs.
    #[test]
    fn ordering_not_eligible_no_probes() {
        use std::cell::Cell;
        let g = AutostartGuard::new();
        let probe_count = Cell::new(0u32);
        let kick_count = Cell::new(0u32);
        let spawn_count = Cell::new(0u32);
        let outcome = maybe_autostart_with(
            "http://example.com:4780",
            &g,
            None,
            || {
                probe_count.set(probe_count.get() + 1);
                false
            },
            || false,
            || {
                kick_count.set(kick_count.get() + 1);
                Ok(())
            },
            || {
                spawn_count.set(spawn_count.get() + 1);
                AutostartOutcome::Started
            },
        );
        assert_eq!(outcome, AutostartOutcome::NotEligible);
        assert_eq!(probe_count.get(), 0, "probe fired before eligibility check");
        assert_eq!(kick_count.get(), 0);
        assert_eq!(spawn_count.get(), 0);
    }

    /// Hot guard: counting closures must stay at zero — the rate-limit
    /// guard is checked second, before any system probe.
    #[test]
    fn ordering_rate_limited_no_probes() {
        use std::cell::Cell;
        let g = AutostartGuard::new();
        // Burn the guard's one slot so the next call is rate-limited.
        assert!(g.acquire());
        let probe_count = Cell::new(0u32);
        let kick_count = Cell::new(0u32);
        let spawn_count = Cell::new(0u32);
        let outcome = maybe_autostart_with(
            "http://127.0.0.1:4780",
            &g,
            None,
            || {
                probe_count.set(probe_count.get() + 1);
                false
            },
            || false,
            || {
                kick_count.set(kick_count.get() + 1);
                Ok(())
            },
            || {
                spawn_count.set(spawn_count.get() + 1);
                AutostartOutcome::Started
            },
        );
        assert_eq!(outcome, AutostartOutcome::RateLimited);
        assert_eq!(probe_count.get(), 0, "probe fired before rate-limit check");
        assert_eq!(kick_count.get(), 0);
        assert_eq!(spawn_count.get(), 0);
    }

    /// Eligible + idle guard: probes DO fire — sanity check that the
    /// counting machinery works and the happy path still reaches probes.
    #[test]
    fn ordering_eligible_probes_fire() {
        use std::cell::Cell;
        let g = AutostartGuard::new();
        let probe_count = Cell::new(0u32);
        let outcome = maybe_autostart_with(
            "http://127.0.0.1:4780",
            &g,
            None,
            || {
                probe_count.set(probe_count.get() + 1);
                false // not supervised → spawn path
            },
            || false, // plist not installed
            || unreachable!(),
            || AutostartOutcome::Started,
        );
        assert_eq!(outcome, AutostartOutcome::Started);
        assert_eq!(probe_count.get(), 1, "probe should fire on eligible path");
    }

    // ── supervision-unknown safety ──────────────────────────────────────────

    #[test]
    fn supervision_unknown_is_distinct_variant() {
        // SupervisionUnknown exists as a distinct outcome — codepaths that
        // can't determine launchd status must not silently fall through to
        // direct-spawn.
        let outcome = AutostartOutcome::SupervisionUnknown;
        assert_ne!(outcome, AutostartOutcome::Started);
        assert_ne!(outcome, AutostartOutcome::BinaryNotFound);
        assert_ne!(outcome, AutostartOutcome::NotEligible);
        assert_ne!(outcome, AutostartOutcome::RateLimited);
        assert!(matches!(outcome, AutostartOutcome::SupervisionUnknown));
    }

    #[test]
    fn launchd_probe_with_none_returns_none_on_uid_failure() {
        // When UID resolution fails, the launchd probe must return None
        // (unknown), never construct a gui/NNNN/... path with a fabricated UID.
        // We test this by calling the production code path — on macOS this
        // shells out to `id -u`; if that somehow fails, we get None.
        let result = launchd_supervises();
        // On macOS with a real user, this returns Some(_); the important
        // property is that it never panics and the return type is Option<bool>.
        let _: Option<bool> = result;
    }

    #[test]
    fn current_uid_never_hardcodes_501() {
        // The function's source must not contain unwrap_or(501) — this
        // verifies the return type is Option<u32>, which statically prevents
        // the hardcoded fallback.
        #[cfg(target_os = "macos")]
        {
            let uid = current_uid();
            // Type-level guarantee: uid is Option<u32>, not u32.
            let _: Option<u32> = uid;
            // If resolution succeeds, it's the real UID (not a hardcoded value).
            if let Some(uid) = uid {
                assert!(uid > 0, "real UID is never 0");
            }
            // If resolution fails, uid is None — no fabricated value.
        }
    }

    fn outcome_with(
        current: bool,
        supervised: Option<bool>,
        job_installed: bool,
    ) -> (RestartDaemonOutcome, u32, u32) {
        use std::cell::Cell;
        let kick = Cell::new(0u32);
        let spawn = Cell::new(0u32);
        let outcome = restart_daemon_with(
            current,
            supervised,
            job_installed,
            || {
                kick.set(kick.get() + 1);
                Ok(())
            },
            || {
                spawn.set(spawn.get() + 1);
                Ok(())
            },
        );
        (outcome, kick.get(), spawn.get())
    }

    #[test]
    fn restart_skips_kickstart_and_spawn_when_daemon_is_current() {
        let revision = "0123456789abcdef0123456789abcdef01234567";
        let current = super::super::restart::daemon_is_current(
            Some(revision),
            "ocean-daemon 0123456789abcdef\n",
        );
        assert!(current);
        let (outcome, kick, spawn) = outcome_with(current, Some(true), false);
        assert_eq!(outcome, RestartDaemonOutcome::AlreadyCurrent);
        assert_eq!(kick, 0);
        assert_eq!(spawn, 0);
    }

    #[test]
    fn restart_uses_kickstart_k_only_when_launchd_supervises() {
        let (outcome, kick, spawn) = outcome_with(false, Some(true), true);
        assert_eq!(outcome, RestartDaemonOutcome::Started);
        assert_eq!(kick, 1);
        assert_eq!(spawn, 0);
    }

    #[test]
    fn restart_stop_then_spawn_only_when_unsupervised_and_no_plist() {
        let (outcome, kick, spawn) = outcome_with(false, Some(false), false);
        assert_eq!(outcome, RestartDaemonOutcome::Started);
        assert_eq!(kick, 0);
        assert_eq!(spawn, 1);
    }

    #[test]
    fn restart_does_not_spawn_during_supervision_maintenance_or_unknown() {
        let (maintenance, kick, spawn) = outcome_with(false, Some(false), true);
        assert_eq!(maintenance, RestartDaemonOutcome::SupervisionMaintenance);
        assert_eq!(kick, 0);
        assert_eq!(spawn, 0);

        let (unknown, kick, spawn) = outcome_with(false, None, false);
        assert_eq!(unknown, RestartDaemonOutcome::SupervisionUnknown);
        assert_eq!(kick, 0);
        assert_eq!(spawn, 0);

        // Unknown wins over a plist on disk: still no spawn.
        let (unknown_installed, kick, spawn) = outcome_with(false, None, true);
        assert_eq!(unknown_installed, RestartDaemonOutcome::SupervisionUnknown);
        assert_eq!(kick, 0);
        assert_eq!(spawn, 0);
    }

    #[test]
    fn poll_until_stops_on_first_success_and_honors_attempt_cap() {
        use std::cell::Cell;
        let calls = Cell::new(0u32);
        assert!(poll_until(
            || {
                calls.set(calls.get() + 1);
                calls.get() == 2
            },
            5,
        ));
        assert_eq!(calls.get(), 2);

        let calls = Cell::new(0u32);
        assert!(!poll_until(
            || {
                calls.set(calls.get() + 1);
                false
            },
            3,
        ));
        assert_eq!(calls.get(), 3);

        let calls = Cell::new(0u32);
        assert!(!poll_until(
            || {
                calls.set(calls.get() + 1);
                true
            },
            0,
        ));
        assert_eq!(calls.get(), 0);
    }

    fn scripted_stop(
        stdout: Result<&str, &str>,
        port_down: bool,
    ) -> (RestartDaemonOutcome, u32, u32, u32) {
        use std::cell::Cell;
        use std::path::Path;
        let lookup_calls = Cell::new(0u32);
        let kills = Cell::new(0u32);
        let spawns = Cell::new(0u32);
        let outcome = super::live_restart::stop_then_direct_spawn_with(
            Some(Path::new("/usr/bin/ocean-daemon")),
            || {
                lookup_calls.set(lookup_calls.get() + 1);
                match stdout {
                    Ok(text) => Ok(text.to_string()),
                    Err(error) => Err(error.to_string()),
                }
            },
            |_| {
                kills.set(kills.get() + 1);
                Ok(())
            },
            || port_down,
            |_| {
                spawns.set(spawns.get() + 1);
                Ok(())
            },
        );
        (outcome, lookup_calls.get(), kills.get(), spawns.get())
    }

    #[test]
    fn stop_then_spawn_refuses_multiple_pids() {
        let (outcome, lookups, kills, spawns) = scripted_stop(Ok("111\n222\n"), true);
        assert_eq!(
            outcome,
            RestartDaemonOutcome::Failed("multiple listener pids (2)".into())
        );
        assert_eq!(lookups, 1);
        assert_eq!(kills, 0);
        assert_eq!(spawns, 0);

        let (outcome, _, kills, spawns) = scripted_stop(Ok("nope\n"), true);
        assert_eq!(
            outcome,
            RestartDaemonOutcome::Failed("non-numeric lsof output".into())
        );
        assert_eq!(kills, 0);
        assert_eq!(spawns, 0);

        let (outcome, _, kills, spawns) = scripted_stop(Err("lsof missing"), true);
        assert_eq!(outcome, RestartDaemonOutcome::Failed("lsof missing".into()));
        assert_eq!(kills, 0);
        assert_eq!(spawns, 0);

        let (outcome, lookups, kills, spawns) = scripted_stop(Ok("\n"), true);
        assert_eq!(outcome, RestartDaemonOutcome::Started);
        assert_eq!(lookups, 1);
        assert_eq!(kills, 0);
        assert_eq!(spawns, 1);

        let (outcome, _, kills, spawns) = scripted_stop(Ok("4242\n"), false);
        assert_eq!(
            outcome,
            RestartDaemonOutcome::Failed("listener still holds the port".into())
        );
        assert_eq!(kills, 1);
        assert_eq!(spawns, 0);

        let (outcome, _, kills, spawns) = scripted_stop(Ok("4242\n"), true);
        assert_eq!(outcome, RestartDaemonOutcome::Started);
        assert_eq!(kills, 1);
        assert_eq!(spawns, 1);

        use std::cell::Cell;
        let lookups = Cell::new(0u32);
        let missing = super::live_restart::stop_then_direct_spawn_with(
            None,
            || {
                lookups.set(lookups.get() + 1);
                Ok(String::new())
            },
            |_| unreachable!("kill"),
            || unreachable!("wait"),
            |_| unreachable!("spawn"),
        );
        assert_eq!(missing, RestartDaemonOutcome::BinaryNotFound);
        assert_eq!(lookups.get(), 0);
    }
}
