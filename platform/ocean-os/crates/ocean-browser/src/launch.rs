//! Chrome discovery + launch flag assembly. The flag list is pure and unit
//! tested; the actual spawn is delegated to chromiumoxide.

use std::path::{Path, PathBuf};

use chromiumoxide::browser::{Browser, BrowserConfig};
use futures::StreamExt;
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::error::BrowserError;

/// Inputs that determine how Chrome is launched.
#[derive(Debug, Clone)]
pub struct LaunchConfig {
    /// Persistent profile dir so logins survive restarts. Point this at the
    /// user's real Chrome data dir to inherit all existing logins.
    pub profile_dir: PathBuf,
    /// Chrome's `--profile-directory` (e.g. "Default") — which profile *inside*
    /// the data dir to use. None lets Chrome pick its default.
    pub profile_directory: Option<String>,
    /// Unpacked extension to preload (the Ocean cockpit). None in tests/headless.
    pub extension_dir: Option<PathBuf>,
    /// Explicit Chrome binary to launch. Set this to Chrome for Testing — current
    /// stable Chrome (137+) removed `--load-extension`, so the cockpit extension
    /// will NOT auto-load there; CfT still honors it. None lets chromiumoxide
    /// auto-detect a system Chrome.
    pub chrome_executable: Option<PathBuf>,
    pub headless: bool,
    /// 0 lets the OS pick a free port.
    pub port: u16,
}

impl LaunchConfig {
    /// Assemble the raw chrome CLI args. Pure — unit tested.
    pub fn to_args(&self) -> Vec<String> {
        let mut args = vec![
            format!("--user-data-dir={}", self.profile_dir.display()),
            format!("--remote-debugging-port={}", self.port),
            "--no-first-run".to_string(),
            "--no-default-browser-check".to_string(),
        ];
        if let Some(profile) = &self.profile_directory {
            args.push(format!("--profile-directory={profile}"));
        }
        if self.headless {
            args.push("--headless=new".to_string());
        }
        if let Some(ext) = self.extension_dir.as_ref().filter(|_| !self.headless) {
            args.push(format!("--load-extension={}", ext.display()));
            // Extensions are disabled in headless; only meaningful headful.
            args.push(format!("--disable-extensions-except={}", ext.display()));
        }
        args
    }
}

/// An owned, session-only Chrome user-data directory, removed on drop.
#[derive(Debug)]
pub struct TempProfileDir {
    path: PathBuf,
}

impl TempProfileDir {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempProfileDir {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(%error, "could not remove temporary Chrome profile");
            }
        }
    }
}

fn profile_io(error: std::io::Error) -> BrowserError {
    BrowserError::Launch(format!("temporary Chrome profile: {error}"))
}

// Resolve missing paths without creating anything (including symlink ancestors).
fn canonical_location(path: &Path) -> std::io::Result<PathBuf> {
    if path.exists() {
        return path.canonicalize();
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(
        canonical_location(parent)?.join(path.file_name().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid profile path")
        })?),
    )
}

fn everyday_profile(path: &Path) -> bool {
    let roots: Vec<_> = ["CHROME_CONFIG_HOME", "XDG_CONFIG_HOME", "LOCALAPPDATA"]
        .iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .collect();
    everyday_profile_in(path, &roots)
}

fn everyday_profile_in(path: &Path, roots: &[PathBuf]) -> bool {
    let normalized = path.to_string_lossy().replace('\\', "/").to_lowercase();
    let normalized = format!("/{}/", normalized.trim_matches('/'));
    let linux = [
        "google-chrome",
        "google-chrome-beta",
        "google-chrome-unstable",
        "chromium",
        "chromium-browser",
    ];
    let standard = linux
        .iter()
        .any(|name| normalized.contains(&format!("/.config/{name}/")))
        || ["chrome", "chrome beta", "chrome dev", "chrome canary"]
            .iter()
            .any(|name| {
                normalized.contains(&format!("/library/application support/google/{name}/"))
            })
        || ["chrome", "chrome beta", "chrome dev", "chrome sxs"]
            .iter()
            .any(|name| normalized.contains(&format!("/appdata/local/google/{name}/user data/")));
    standard
        || roots.iter().any(|root| {
            linux
                .iter()
                .map(|name| root.join(name))
                .chain(
                    ["Chrome", "Chrome Beta", "Chrome Dev", "Chrome SxS"]
                        .iter()
                        .map(|name| root.join("Google").join(name).join("User Data")),
                )
                .any(|candidate| {
                    path.starts_with(&candidate)
                        || canonical_location(&candidate)
                            .is_ok_and(|candidate| path.starts_with(candidate))
                })
        })
}

fn copy_profile(src: &Path, dest: &Path) -> Result<(), BrowserError> {
    for entry in std::fs::read_dir(src).map_err(profile_io)? {
        let entry = entry.map_err(profile_io)?;
        if matches!(
            entry.file_name().to_str(),
            Some(
                "SingletonLock"
                    | "SingletonSocket"
                    | "SingletonCookie"
                    | "DevToolsActivePort"
                    | "LOCK"
                    | "RunningChromeVersion"
            )
        ) {
            continue;
        }
        // Never follow symlinks, even valid ones: a seed must not lead us into
        // another user's profile or create shared mutable state.
        let kind = entry.file_type().map_err(profile_io)?;
        let target = dest.join(entry.file_name());
        if kind.is_dir() {
            std::fs::create_dir(&target).map_err(profile_io)?;
            copy_profile(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target).map_err(profile_io)?;
        }
    }
    Ok(())
}

/// Copy an optional dedicated seed into a unique, owned temporary profile.
/// Everyday Chrome profiles and symlinks inside seeds are never imported.
pub fn prepare_isolated_profile(
    temp_root: Option<&Path>,
    seed_profile: Option<&Path>,
) -> Result<TempProfileDir, BrowserError> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seed = seed_profile
        .map(|src| {
            let canonical = src.canonicalize().map_err(profile_io)?;
            if !canonical.is_dir() || everyday_profile(src) || everyday_profile(&canonical) {
                return Err(BrowserError::Launch(
                    "seed must be a dedicated directory, not an everyday Chrome profile".into(),
                ));
            }
            Ok(canonical)
        })
        .transpose()?;
    let root = temp_root
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    let root = canonical_location(&root).map_err(profile_io)?;
    if seed.as_ref().is_some_and(|src| root.starts_with(src)) {
        return Err(BrowserError::Launch(
            "temporary root must be outside the seed".into(),
        ));
    }
    std::fs::create_dir_all(&root).map_err(profile_io)?;
    let root = root.canonicalize().map_err(profile_io)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    loop {
        let path = root.join(format!(
            "ocean-chrome-{}-{stamp:x}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&path) {
            Ok(()) => {
                let profile = TempProfileDir { path };
                if let Some(src) = &seed {
                    copy_profile(src, profile.path())?;
                }
                return Ok(profile);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(profile_io(error)),
        }
    }
}

/// A browser connection and the process/profile resources owned by this session.
pub struct LaunchedChrome {
    pub browser: Browser,
    profile_dir: PathBuf,
    process: ProcessProfile,
    handler: tokio::task::JoinHandle<()>,
}

// Own the child BEFORE the CDP handshake, so cancelling startup and close use
// the same backstop. Drop only transfers ownership to a reaper: it never waits
// on termination. If the OS cannot kill/reap yet, retain the profile there rather
// than deleting live data or blocking the caller/runtime shutdown indefinitely.
#[derive(Default)]
struct ProcessProfile {
    child: Option<tokio::process::Child>,
    temp_profile: Option<TempProfileDir>,
}

impl ProcessProfile {
    fn cleanup(&mut self) -> tokio::sync::oneshot::Receiver<()> {
        let (done, completion) = tokio::sync::oneshot::channel();
        let child = self.child.take();
        let profile = self.temp_profile.take();
        std::thread::spawn(move || {
            if let Some(mut child) = child {
                let mut killed = false;
                loop {
                    if !killed {
                        killed = child.start_kill().is_ok();
                        if !killed {
                            tracing::warn!(
                                "Chrome termination failed; retaining profile and retrying"
                            );
                        }
                    }
                    match child.try_wait() {
                        Ok(Some(_)) => break,
                        _ => std::thread::sleep(std::time::Duration::from_millis(if killed {
                            10
                        } else {
                            1000
                        })),
                    }
                }
            }
            drop(profile);
            let _ = done.send(());
        });
        completion
    }
}

impl Drop for ProcessProfile {
    fn drop(&mut self) {
        if self.child.is_some() || self.temp_profile.is_some() {
            self.cleanup();
        }
    }
}

impl LaunchedChrome {
    pub fn profile_dir(&self) -> &Path {
        &self.profile_dir
    }

    /// Disconnect CDP, then kill/reap only our process and remove its profile.
    pub async fn close(mut self) {
        self.handler.abort();
        let _ = (&mut self.handler).await;
        // The cleanup thread retains ownership even if this await is cancelled.
        let _ = self.process.cleanup().await;
    }
}

impl Drop for LaunchedChrome {
    fn drop(&mut self) {
        self.handler.abort();
    }
}

/// Spawn the CDP handler-polling task that keeps a Browser making progress.
pub(crate) fn spawn_handler(mut handler: chromiumoxide::Handler) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(ev) = handler.next().await {
            if ev.is_err() {
                break;
            }
        }
    })
}

/// Return the exact live CDP WebSocket recorded in DevToolsActivePort. Verify
/// both the port and browser identity: a stale port can belong to another session.
pub(crate) async fn running_cdp_endpoint(cfg: &LaunchConfig) -> Option<String> {
    let port_file = cfg.profile_dir.join("DevToolsActivePort");
    let contents = std::fs::read_to_string(&port_file).ok()?;
    let mut lines = contents.lines();
    let port: u16 = lines.next()?.trim().parse().ok()?;
    let recorded_path = lines.next()?.trim();
    if !recorded_path.starts_with("/devtools/browser/") {
        return None;
    }
    let url = format!("http://127.0.0.1:{port}");
    let version: serde_json::Value = reqwest::Client::new()
        .get(format!("{url}/json/version"))
        .timeout(std::time::Duration::from_secs(2))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()?;
    let live = reqwest::Url::parse(version.get("webSocketDebuggerUrl")?.as_str()?).ok()?;
    if live.scheme() != "ws" || live.port() != Some(port) || live.path() != recorded_path {
        return None;
    }
    // Connect to the verified identity directly; a second HTTP discovery would
    // reintroduce the port-reuse race. Never trust the advertised hostname.
    Some(format!("ws://127.0.0.1:{port}{recorded_path}"))
}

/// Attach as a SECOND CDP client to an already-running Chrome on this profile,
/// without owning or launching a process. Returns the connected [`Browser`]
/// (handler task spawned), or `None` if no live Chrome is reachable on the
/// profile's `DevToolsActivePort`.
///
/// This is the seam the daemon's `/v1/browser/screencast` + `/v1/browser/input`
/// endpoints use to mirror the agent's live browser: they attach to the SAME
/// Chrome the agent is already driving, never launch their own (a second
/// instance would fight the profile's `SingletonLock` and wouldn't be the page
/// the agent controls). Because [`Browser::connect`] owns no child process,
/// dropping the returned [`Browser`] closes only the CDP websocket — it does
/// NOT kill the agent's Chrome.
pub async fn attach_running(cfg: &LaunchConfig) -> Option<Browser> {
    let endpoint = running_cdp_endpoint(cfg).await?;
    match Browser::connect(endpoint.clone()).await {
        Ok((browser, handler)) => {
            spawn_handler(handler);
            tracing::info!(%endpoint, "attached to running Chrome (screencast/input)");
            Some(browser)
        }
        Err(e) => {
            tracing::warn!(error = %e, %endpoint, "attach to running Chrome failed");
            None
        }
    }
}

/// Connect to (attach) or launch Chrome. ATTACH-FIRST: if a Chrome is already
/// alive on this profile we connect to it over CDP rather than launching a
/// second instance (which would fail on the profile's SingletonLock). Only when
/// nothing is running do we launch fresh.
pub async fn launch(cfg: &LaunchConfig) -> Result<LaunchedChrome, BrowserError> {
    if let Some(endpoint) = running_cdp_endpoint(cfg).await {
        match Browser::connect(endpoint.clone()).await {
            Ok((browser, handler)) => {
                let handler = spawn_handler(handler);
                tracing::info!(%endpoint, "attached to already-running Chrome");
                return Ok(LaunchedChrome {
                    browser,
                    profile_dir: cfg.profile_dir.clone(),
                    process: ProcessProfile::default(),
                    handler,
                });
            }
            Err(e) => {
                tracing::warn!(error = %e, "attach to running Chrome failed; launching fresh");
            }
        }
    }
    launch_fresh(cfg, None).await
}

/// Launch a fresh process in a per-session copy, never probing or attaching
/// to Chrome on the persistent profile in `cfg`.
pub async fn launch_isolated(
    cfg: &LaunchConfig,
    temp_root: Option<&Path>,
    seed_profile: Option<&Path>,
) -> Result<LaunchedChrome, BrowserError> {
    let temp_root = temp_root.map(Path::to_path_buf);
    let seed_profile = seed_profile.map(Path::to_path_buf);
    let profile = tokio::task::spawn_blocking(move || {
        prepare_isolated_profile(temp_root.as_deref(), seed_profile.as_deref())
    })
    .await
    .map_err(|_| BrowserError::Launch("profile worker failed".into()))??;
    let mut isolated = cfg.clone();
    isolated.profile_dir = profile.path().to_path_buf();
    isolated.port = 0;
    launch_fresh(&isolated, Some(profile)).await
}

/// Attach to one session's directory without owning its process or profile.
pub async fn attach_running_dir(profile_dir: &Path) -> Option<Browser> {
    attach_running(&LaunchConfig {
        profile_dir: profile_dir.to_path_buf(),
        profile_directory: None,
        extension_dir: None,
        chrome_executable: None,
        headless: false,
        port: 0,
    })
    .await
}

/// Launch a brand-new Chrome via chromiumoxide using our flag set.
async fn launch_fresh(
    cfg: &LaunchConfig,
    temp_profile: Option<TempProfileDir>,
) -> Result<LaunchedChrome, BrowserError> {
    let mut process = ProcessProfile {
        child: None,
        temp_profile,
    };
    match connect_fresh(cfg, &mut process).await {
        Ok((browser, handler)) => Ok(LaunchedChrome {
            browser,
            profile_dir: cfg.profile_dir.clone(),
            process,
            handler: spawn_handler(handler),
        }),
        Err(error) => {
            let _ = process.cleanup().await;
            Err(error)
        }
    }
}

async fn connect_fresh(
    cfg: &LaunchConfig,
    process: &mut ProcessProfile,
) -> Result<(Browser, chromiumoxide::Handler), BrowserError> {
    // NOTE: chromiumoxide's `.arg()` parses a bare flag (no leading `--`); it
    // adds the dashes itself. And it injects `--disable-extensions` UNLESS you
    // register extensions via `.extension()`, which also emits `--load-extension`.
    //
    // We `.disable_default_args()` to strip chromiumoxide's automation tells —
    // notably `enable-automation` (sites like Google detect it and refuse
    // sign-in) and `disable-sync` (logs the profile out of Chrome sync). Then we
    // re-add ONLY the harmless flags we actually want.
    let mut builder = BrowserConfig::builder()
        .user_data_dir(&cfg.profile_dir)
        .disable_default_args();
    if let Some(exe) = &cfg.chrome_executable {
        builder = builder.chrome_executable(exe);
    }
    let mut builder = builder
        .arg("no-first-run")
        .arg("no-default-browser-check")
        // Hides the navigator.webdriver tell so login flows behave normally.
        .arg("disable-blink-features=AutomationControlled");
    if let Some(profile) = &cfg.profile_directory {
        builder = builder.arg(format!("profile-directory={profile}"));
    }
    if cfg.headless {
        builder = builder.new_headless_mode();
    } else {
        builder = builder.with_head();
    }
    if let Some(ext) = cfg.extension_dir.as_ref().filter(|_| !cfg.headless) {
        builder = builder.extension(ext.display().to_string());
        // Recent Chrome (127+) ignores --load-extension unless this feature
        // kill-switch is set. Without it the extension silently never loads.
        builder = builder.arg("disable-features=DisableLoadExtensionCommandLineSwitch");
    }
    let config = builder
        .build()
        .map_err(|e| BrowserError::Launch(e.to_string()))?;

    process.child = Some(config.launch().map_err(profile_io)?.into_inner());
    let stderr = process
        .child
        .as_mut()
        .unwrap()
        .stderr
        .take()
        .ok_or_else(|| BrowserError::Launch("Chrome stderr unavailable".into()))?;
    let mut lines = BufReader::new(stderr).lines();
    let startup = async {
        while let Some(line) = lines.next_line().await.map_err(profile_io)? {
            if let Some(endpoint) = line.strip_prefix("DevTools listening on ") {
                return Browser::connect(endpoint.trim())
                    .await
                    .map_err(|_| BrowserError::Launch("Chrome CDP connection failed".into()));
            }
        }
        Err(BrowserError::Launch(
            "Chrome exited before CDP startup".into(),
        ))
    };
    let (browser, handler) = tokio::time::timeout(std::time::Duration::from_secs(20), startup)
        .await
        .map_err(|_| BrowserError::Launch("Chrome startup timed out".into()))??;
    // Preserve the stderr pipe for Chrome's lifetime, as Browser::launch does.
    process.child.as_mut().unwrap().stderr = Some(lines.into_inner().into_inner());
    Ok((browser, handler))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    struct AbortTaskOnDrop<T> {
        handle: Option<tokio::task::JoinHandle<T>>,
    }

    #[cfg(unix)]
    impl<T> AbortTaskOnDrop<T> {
        fn new(handle: tokio::task::JoinHandle<T>) -> Self {
            Self {
                handle: Some(handle),
            }
        }

        fn abort(&self) {
            if let Some(handle) = &self.handle {
                handle.abort();
            }
        }

        async fn join(&mut self) -> Result<T, tokio::task::JoinError> {
            self.handle
                .take()
                .expect("test task handle can only be joined once")
                .await
        }
    }

    #[cfg(unix)]
    impl<T> Drop for AbortTaskOnDrop<T> {
        fn drop(&mut self) {
            if let Some(handle) = &self.handle {
                handle.abort();
            }
        }
    }

    #[cfg(unix)]
    struct PidCleanup {
        pid: i32,
        identity: String,
        armed: bool,
    }

    #[cfg(unix)]
    impl PidCleanup {
        fn disarm(&mut self) {
            self.armed = false;
        }
    }

    #[cfg(unix)]
    impl Drop for PidCleanup {
        fn drop(&mut self) {
            if self.armed
                && process_command(self.pid).is_some_and(|command| command.contains(&self.identity))
            {
                // SAFETY: the PID still identifies this test's uniquely-named
                // executable; a reused unrelated PID is never signalled.
                unsafe {
                    libc::kill(self.pid, libc::SIGKILL);
                }
            }
        }
    }

    #[cfg(unix)]
    fn scratch_dir() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ocean-browser-launch-{nanos:x}-{count}"));
        std::fs::create_dir_all(&dir).expect("create browser launch scratch dir");
        dir
    }

    #[cfg(unix)]
    async fn wait_for_pid(path: &Path) -> i32 {
        // Waits for the spawned fake browser to write its PID marker. The old
        // 2s budget (100 * 20ms) flaked under full-suite parallel load, where
        // the spawn can take longer than two seconds to land its write — the
        // same anatomy as the herdr marker flake (see
        // `ocean-tui::shell::herdr::wait_for_marker`). Widen to 5s; the parse
        // succeeding, not the clock, still decides success.
        for _ in 0..250 {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(pid) = text.trim().parse::<i32>() {
                    return pid;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!(
            "fake browser PID marker was not written within 5s: {}",
            path.display()
        );
    }

    #[cfg(unix)]
    fn process_command(pid: i32) -> Option<String> {
        let output = std::process::Command::new("ps")
            .args(["-o", "command=", "-p", &pid.to_string()])
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    #[cfg(unix)]
    fn process_is_running(pid: i32) -> bool {
        // SAFETY: signal 0 probes process existence without sending a signal.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return false;
        }
        let output = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output();
        match output {
            Ok(output) if output.status.success() => !String::from_utf8_lossy(&output.stdout)
                .trim_start()
                .starts_with('Z'),
            _ => false,
        }
    }

    #[cfg(unix)]
    async fn wait_until_not_running(pid: i32) -> bool {
        // Same 2s-budget exposure as `wait_for_pid` above, one hop removed:
        // the only caller asserts on this bool, so a teardown that takes
        // longer than the budget under parallel load fails the test rather
        // than waiting for the process to actually go. Widened to match.
        for _ in 0..250 {
            if !process_is_running(pid) {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        false
    }

    #[test]
    fn flags_include_profile_and_extension() {
        let cfg = LaunchConfig {
            profile_dir: Path::new("/tmp/ocean-profile").to_path_buf(),
            profile_directory: None,
            extension_dir: Some(Path::new("/tmp/ocean-ext").to_path_buf()),
            chrome_executable: None,
            headless: false,
            port: 0,
        };
        let args = cfg.to_args();
        assert!(args
            .iter()
            .any(|a| a == "--user-data-dir=/tmp/ocean-profile"));
        assert!(args.iter().any(|a| a == "--load-extension=/tmp/ocean-ext"));
        assert!(args
            .iter()
            .any(|a| a.starts_with("--remote-debugging-port=")));
        assert!(!args.iter().any(|a| a == "--headless=new"));
        assert!(!args.iter().any(|a| a.starts_with("--profile-directory")));
    }

    #[test]
    fn headless_adds_flag_and_omits_extensions() {
        let cfg = LaunchConfig {
            profile_dir: Path::new("/tmp/p").to_path_buf(),
            profile_directory: None,
            extension_dir: Some(PathBuf::from("/tmp/extension")),
            chrome_executable: None,
            headless: true,
            port: 9333,
        };
        let args = cfg.to_args();
        assert!(args.iter().any(|a| a == "--headless=new"));
        assert!(args.iter().any(|a| a == "--remote-debugging-port=9333"));
        assert!(!args.iter().any(|a| a.contains("extension")));
    }

    #[test]
    fn flags_include_profile_directory_when_set() {
        let cfg = LaunchConfig {
            profile_dir: Path::new("/tmp/real-chrome").to_path_buf(),
            profile_directory: Some("Default".to_string()),
            extension_dir: None,
            chrome_executable: None,
            headless: false,
            port: 0,
        };
        let args = cfg.to_args();
        assert!(args.iter().any(|a| a == "--user-data-dir=/tmp/real-chrome"));
        assert!(args.iter().any(|a| a == "--profile-directory=Default"));
    }

    fn test_root() -> TempProfileDir {
        prepare_isolated_profile(None, None).expect("create test root")
    }

    #[test]
    fn isolated_profiles_copy_seed_skip_runtime_files_and_cleanup() {
        let root = test_root();
        let seed = root.path().join("seed");
        std::fs::create_dir_all(seed.join("Default")).unwrap();
        std::fs::write(seed.join("Default/Preferences"), "original").unwrap();
        let runtime_files = [
            "SingletonLock",
            "SingletonSocket",
            "SingletonCookie",
            "DevToolsActivePort",
            "LOCK",
            "RunningChromeVersion",
        ];
        for name in runtime_files {
            std::fs::write(seed.join(name), "stale").unwrap();
            std::fs::write(seed.join("Default").join(name), "stale").unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(seed.join("missing"), seed.join("broken-link")).unwrap();
            symlink(seed.join("Default"), seed.join("linked-dir")).unwrap();
            symlink(seed.join("Default/Preferences"), seed.join("linked-file")).unwrap();
            assert!(std::process::Command::new("mkfifo")
                .arg(seed.join("other-pipe"))
                .status()
                .unwrap()
                .success());
        }
        let profile = prepare_isolated_profile(Some(root.path()), Some(&seed)).unwrap();
        let other = prepare_isolated_profile(Some(root.path()), None).unwrap();
        assert_ne!(profile.path(), other.path());
        assert_eq!(
            std::fs::read_to_string(profile.path().join("Default/Preferences")).unwrap(),
            "original"
        );
        for name in runtime_files {
            assert!(!profile.path().join(name).exists());
            assert!(!profile.path().join("Default").join(name).exists());
            assert_eq!(std::fs::read_to_string(seed.join(name)).unwrap(), "stale");
        }
        #[cfg(unix)]
        for name in ["broken-link", "linked-dir", "linked-file", "other-pipe"] {
            assert!(std::fs::symlink_metadata(profile.path().join(name)).is_err());
        }
        std::fs::write(profile.path().join("Default/Preferences"), "changed").unwrap();
        assert_eq!(
            std::fs::read_to_string(seed.join("Default/Preferences")).unwrap(),
            "original"
        );
        let path = profile.path().to_path_buf();
        drop(profile);
        assert!(!path.exists());
        assert!(seed.exists());
    }

    #[test]
    fn isolated_profiles_reject_user_profiles_and_invalid_seeds() {
        let root = test_root();
        for standard in [
            "Library/Application Support/Google/Chrome",
            ".config/google-chrome",
            ".config/google-chrome-beta",
            ".config/google-chrome-unstable",
            "Library/Application Support/Google/Chrome Beta",
            "Library/Application Support/Google/Chrome Dev",
            "Library/Application Support/Google/Chrome Canary",
            "AppData/Local/Google/Chrome Beta/User Data",
            "AppData/Local/Google/Chrome Dev/User Data",
            "AppData/Local/Google/Chrome SxS/User Data",
            "AppData/Local/Google/Chrome/User Data",
        ] {
            let src = root.path().join(standard);
            std::fs::create_dir_all(src.join("Default")).unwrap();
            for path in [&src, &src.join("Default")] {
                assert!(matches!(
                    prepare_isolated_profile(Some(root.path()), Some(path)),
                    Err(BrowserError::Launch(_))
                ));
            }
            #[cfg(unix)]
            {
                let alias = root.path().join("alias");
                std::os::unix::fs::symlink(&src, &alias).unwrap();
                assert!(matches!(
                    prepare_isolated_profile(Some(root.path()), Some(&alias)),
                    Err(BrowserError::Launch(_))
                ));
                std::fs::remove_file(alias).unwrap();
            }
        }
        let file = root.path().join("file");
        std::fs::write(&file, "not a directory").unwrap();
        for src in [file, root.path().join("missing")] {
            assert!(matches!(
                prepare_isolated_profile(Some(root.path()), Some(&src)),
                Err(BrowserError::Launch(_))
            ));
        }
        let nested = root.path().join("nested/sessions");
        assert!(prepare_isolated_profile(Some(&nested), Some(root.path())).is_err());
        assert!(
            !root.path().join("nested").exists(),
            "rejection must not mutate seed"
        );
        #[cfg(unix)]
        {
            let outside = test_root();
            let alias = outside.path().join("seed-link");
            std::os::unix::fs::symlink(root.path(), &alias).unwrap();
            assert!(
                prepare_isolated_profile(Some(&alias.join("nested")), Some(root.path())).is_err()
            );
            assert!(!root.path().join("nested").exists());
        }
    }

    async fn wait_for_removal(path: &Path) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while path.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("temporary profile cleanup completed");
    }

    #[test]
    fn custom_config_roots_reject_everyday_seeds() {
        // A child test process lets us configure platform roots without racing
        // other tests or touching the operator's environment/profiles.
        if let Some(root) = std::env::var_os("OCEAN_BROWSER_PROFILE_TEST_ROOT") {
            let root = PathBuf::from(root);
            for suffix in [
                "xdg/google-chrome",
                "chrome/google-chrome-beta",
                "chrome/google-chrome-unstable",
                "local/Google/Chrome Dev/User Data",
            ] {
                let seed = root.join(suffix);
                std::fs::create_dir_all(seed.join("Default")).unwrap();
                for path in [&seed, &seed.join("Default")] {
                    assert!(prepare_isolated_profile(Some(&root), Some(path)).is_err());
                }
                #[cfg(unix)]
                {
                    let alias = root.join("alias");
                    std::os::unix::fs::symlink(&seed, &alias).unwrap();
                    assert!(prepare_isolated_profile(Some(&root), Some(&alias)).is_err());
                    std::fs::remove_file(alias).unwrap();
                }
            }
            return;
        }
        let root = test_root();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "launch::tests::custom_config_roots_reject_everyday_seeds",
            ])
            .env("OCEAN_BROWSER_PROFILE_TEST_ROOT", root.path())
            .env("XDG_CONFIG_HOME", root.path().join("xdg"))
            .env("CHROME_CONFIG_HOME", root.path().join("chrome"))
            .env("LOCALAPPDATA", root.path().join("local"))
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[cfg(unix)]
    async fn cdp_fixture(
        root: &Path,
    ) -> (
        LaunchConfig,
        AbortTaskOnDrop<()>,
        tokio::sync::oneshot::Receiver<()>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        std::fs::write(
            root.join("DevToolsActivePort"),
            format!("{port}\n/devtools/browser/live\n"),
        )
        .unwrap();
        let (closed, disconnected) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                let header_len = loop {
                    let count = stream.peek(&mut request).await.unwrap();
                    assert!(count > 0);
                    if let Some(end) = request[..count]
                        .windows(4)
                        .position(|part| part == b"\r\n\r\n")
                    {
                        break end + 4;
                    }
                    tokio::task::yield_now().await;
                };
                if request.starts_with(b"GET /json/version") {
                    stream.read_exact(&mut request[..header_len]).await.unwrap();
                    let body = format!(
                        r#"{{"webSocketDebuggerUrl":"ws://127.0.0.1:{port}/devtools/browser/live"}}"#
                    );
                    stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
                } else {
                    let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                    while let Some(Ok(_)) = socket.next().await {}
                    let _ = closed.send(());
                    break;
                }
            }
        });
        (
            LaunchConfig {
                profile_dir: root.into(),
                profile_directory: None,
                extension_dir: None,
                chrome_executable: None,
                headless: true,
                port: 9333,
            },
            AbortTaskOnDrop::new(server),
            disconnected,
        )
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn attachment_verifies_browser_identity_and_disconnects_on_close() {
        let root = test_root();
        let (cfg, _server, disconnected) = cdp_fixture(root.path()).await;
        let file = root.path().join("DevToolsActivePort");
        let live = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, live.replace("/live", "/stale")).unwrap();
        assert!(attach_running_dir(root.path()).await.is_none());
        std::fs::write(&file, live).unwrap();
        let chrome = launch(&cfg).await.unwrap();
        assert!(
            chrome.process.child.is_none(),
            "attach-first must not own the browser"
        );
        let handle = crate::BrowserHandle::from_chrome(chrome);
        handle.close().await;
        tokio::time::timeout(std::time::Duration::from_secs(2), disconnected)
            .await
            .unwrap()
            .unwrap();
        assert!(file.exists(), "external browser profile must be preserved");
    }

    #[test]
    fn cancelled_profile_preparation_cleans_abandoned_worker_result() {
        let root = test_root();
        let sessions = root.path().join("sessions");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (release, blocked) = std::sync::mpsc::channel();
            let blocker = tokio::task::spawn_blocking(move || blocked.recv().unwrap());
            let cfg = LaunchConfig {
                profile_dir: root.path().join("unused"),
                profile_directory: None,
                extension_dir: None,
                chrome_executable: Some(root.path().join("missing")),
                headless: true,
                port: 0,
            };
            let task_root = sessions.clone();
            let task =
                tokio::spawn(async move { launch_isolated(&cfg, Some(&task_root), None).await });
            tokio::task::yield_now().await;
            assert!(
                !sessions.exists(),
                "profile preparation must run on the blocking worker"
            );
            task.abort();
            assert!(matches!(task.await, Err(error) if error.is_cancelled()));
            release.send(()).unwrap();
            blocker.await.unwrap();
            // The queued preparation finishes before this sentinel; its abandoned
            // JoinHandle result must drop the RAII profile on the blocking worker.
            tokio::task::spawn_blocking(|| ()).await.unwrap();
            assert!(sessions.exists());
            assert_eq!(std::fs::read_dir(&sessions).unwrap().count(), 0);
        });
    }

    #[tokio::test]
    async fn failed_isolated_launch_removes_temporary_profile() {
        let root = test_root();
        let cfg = LaunchConfig {
            profile_dir: root.path().join("unused-persistent"),
            profile_directory: None,
            extension_dir: None,
            chrome_executable: Some(root.path().join("missing-browser")),
            headless: true,
            port: 0,
        };
        assert!(matches!(
            launch_isolated(&cfg, Some(root.path()), None).await,
            Err(BrowserError::Launch(_))
        ));
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    async fn fake_isolated_browser(root: &Path) -> (LaunchedChrome, PidCleanup) {
        use std::os::unix::fs::PermissionsExt;
        use tokio_tungstenite::accept_async;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            while socket.next().await.is_some() {}
        });
        let _server = AbortTaskOnDrop::new(server);
        let pid_file = root.join("browser.pid");
        let args_file = root.join("browser.args");
        let executable = root.join("fake-browser");
        let fifo = root.join("block.fifo");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        std::fs::write(&executable, format!(
            "#!/bin/sh\nprintf '%s\\n' \"$$\" > \"{}\"\nprintf '%s\\n' \"$@\" > \"{}\"\nprintf 'DevTools listening on ws://{address}/devtools/browser/test\\n' >&2\nread _ < \"{}\"\n",
            pid_file.display(), args_file.display(), fifo.display())).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cfg = LaunchConfig {
            profile_dir: root.join("unused-persistent"),
            profile_directory: None,
            extension_dir: Some(root.join("extension")),
            chrome_executable: Some(executable.clone()),
            headless: true,
            port: 9333,
        };
        let sessions = root.join("sessions");
        let task = tokio::spawn(async move { launch_isolated(&cfg, Some(&sessions), None).await });
        let mut task = AbortTaskOnDrop::new(task);
        let pid = wait_for_pid(&pid_file).await;
        let cleanup = PidCleanup {
            pid,
            identity: executable
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            armed: true,
        };
        let chrome = tokio::time::timeout(std::time::Duration::from_secs(5), task.join())
            .await
            .expect("fake CDP handshake completed")
            .unwrap()
            .unwrap();
        assert!(process_is_running(pid));
        assert!(chrome
            .profile_dir()
            .starts_with(root.join("sessions").canonicalize().unwrap()));
        assert!(chrome.profile_dir().is_dir());
        let args = std::fs::read_to_string(args_file).unwrap();
        assert!(args.lines().any(|arg| arg == "--headless=new"));
        assert!(args.lines().any(|arg| arg == "--remote-debugging-port=0"));
        assert!(!args.lines().any(|arg| arg == "--headless"));
        assert!(!args.contains("load-extension"));
        assert!(!args.contains("unused-persistent"));
        assert!(args.contains(&format!(
            "--user-data-dir={}",
            chrome.profile_dir().display()
        )));
        (chrome, cleanup)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn isolated_close_and_drop_remove_process_and_profile() {
        for explicit_close in [true, false] {
            let root = test_root();
            let (chrome, mut cleanup) = fake_isolated_browser(root.path()).await;
            let profile = chrome.profile_dir().to_path_buf();
            if explicit_close {
                chrome.close().await;
            } else {
                drop(chrome);
            }
            assert!(wait_until_not_running(cleanup.pid).await);
            wait_for_removal(&profile).await;
            cleanup.disarm();
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn isolated_handle_close_guards_all_clones_and_page_calls() {
        let root = test_root();
        let (chrome, mut cleanup) = fake_isolated_browser(root.path()).await;
        let handle = crate::BrowserHandle::from_chrome(chrome);
        let clone = handle.clone();
        let profile = handle.profile_dir();
        tokio::join!(
            async {
                handle.close().await;
                assert!(!profile.exists());
            },
            async {
                clone.close().await;
                assert!(!profile.exists());
            },
        );
        assert!(wait_until_not_running(cleanup.pid).await);
        assert!(!profile.exists());
        assert!(!clone.is_alive().await);
        assert!(matches!(
            clone.active_page().await,
            Err(BrowserError::NoPage)
        ));
        assert!(matches!(
            clone.snapshot_pages().await,
            Err(BrowserError::NoPage)
        ));
        assert!(matches!(
            clone.new_page("about:blank").await,
            Err(BrowserError::NoPage)
        ));
        assert!(clone.active_target_id().await.is_none());
        clone.close().await;
        cleanup.disarm();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelled_handle_close_still_completes_shared_teardown() {
        let root = test_root();
        let (chrome, mut cleanup) = fake_isolated_browser(root.path()).await;
        let handle = crate::BrowserHandle::from_chrome(chrome);
        let profile = handle.profile_dir();
        let guard = handle.inner.lock().await;
        let clone = handle.clone();
        let caller = tokio::spawn(async move { clone.close().await });
        tokio::task::yield_now().await;
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        drop(guard);
        handle.close().await;
        assert!(!profile.exists());
        assert!(wait_until_not_running(cleanup.pid).await);
        cleanup.disarm();
    }

    #[cfg(unix)]
    #[test]
    fn drop_after_runtime_shutdown_is_bounded_and_reaps_before_cleanup() {
        let root = test_root();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (chrome, mut cleanup) = runtime.block_on(fake_isolated_browser(root.path()));
        let profile = chrome.profile_dir().to_path_buf();
        drop(runtime);
        let start = std::time::Instant::now();
        drop(chrome);
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while profile.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!profile.exists());
        assert!(!process_is_running(cleanup.pid));
        cleanup.disarm();
    }

    /// The process/profile guard must own the child before the handshake, so
    /// cancelling startup reaps even a browser that never publishes CDP.
    #[cfg(unix)]
    #[tokio::test]
    async fn cancelled_browser_launch_does_not_orphan_spawned_process() {
        cancelled_launch(false).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelled_isolated_launch_removes_process_and_profile() {
        cancelled_launch(true).await;
    }

    #[cfg(unix)]
    async fn cancelled_launch(isolated: bool) {
        use std::os::unix::fs::PermissionsExt;

        let dir = scratch_dir();
        let _root = TempProfileDir { path: dir.clone() };
        let pid_file = dir.join("browser.pid");
        let executable = dir.join("fake-browser");
        let fifo = dir.join("block.fifo");
        let profile = dir.join("profile");
        std::fs::create_dir_all(&profile).expect("create fake browser profile");
        let mkfifo = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("run mkfifo for fake browser");
        assert!(mkfifo.success(), "mkfifo must create the launch blocker");
        std::fs::write(
            &executable,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$$\" > \"{}\"\nread _ < \"{}\"\n",
                pid_file.display(),
                fifo.display()
            ),
        )
        .expect("write fake browser executable");
        let mut permissions = std::fs::metadata(&executable)
            .expect("stat fake browser executable")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&executable, permissions)
            .expect("make fake browser executable runnable");

        let cfg = LaunchConfig {
            profile_dir: profile,
            profile_directory: None,
            extension_dir: None,
            chrome_executable: Some(executable.clone()),
            headless: true,
            port: 0,
        };
        let temp_root = dir.join("sessions");
        let task_root = temp_root.clone();
        let mut task = AbortTaskOnDrop::new(tokio::spawn(async move {
            if isolated {
                launch_isolated(&cfg, Some(&task_root), None).await
            } else {
                launch(&cfg).await
            }
        }));
        let pid = wait_for_pid(&pid_file).await;
        let identity = executable
            .canonicalize()
            .expect("canonicalize fake browser identity")
            .to_string_lossy()
            .to_string();
        let mut cleanup = PidCleanup {
            pid,
            identity: identity.clone(),
            armed: true,
        };
        assert!(
            process_is_running(pid),
            "fake browser must be live before cancellation"
        );
        assert!(
            process_command(pid).is_some_and(|command| command.contains(&identity)),
            "PID {pid} must still identify the fake browser before cancellation"
        );

        let isolated_profile = isolated.then(|| {
            std::fs::read_dir(&temp_root)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path()
        });
        task.abort();
        let join_result = tokio::time::timeout(std::time::Duration::from_secs(1), task.join())
            .await
            .expect("cancelled browser launch joins before outer deadline");
        let join = match join_result {
            Err(error) => error,
            Ok(_) => panic!("cancelled browser launch task must abort"),
        };
        assert!(join.is_cancelled());
        assert!(
            wait_until_not_running(pid).await,
            "fake browser process {pid} survived cancellation"
        );
        if let Some(profile) = isolated_profile {
            wait_for_removal(&profile).await;
            assert_eq!(std::fs::read_dir(&temp_root).unwrap().count(), 0);
        }
        cleanup.disarm();
    }
}
