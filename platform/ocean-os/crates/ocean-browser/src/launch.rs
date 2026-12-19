//! Chrome discovery + launch flag assembly. The flag list is pure and unit
//! tested; the actual spawn is delegated to chromiumoxide.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use chromiumoxide::browser::{Browser, BrowserConfig};
use futures::StreamExt;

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
        if let Some(ext) = &self.extension_dir {
            args.push(format!("--load-extension={}", ext.display()));
            // Extensions are disabled in headless; only meaningful headful.
            args.push(format!("--disable-extensions-except={}", ext.display()));
        }
        args
    }
}

/// A launched Chrome plus its CDP handler task. Dropping this kills Chrome.
pub struct LaunchedChrome {
    pub browser: Browser,
}

/// Spawn the CDP handler-polling task that keeps a Browser making progress.
pub(crate) fn spawn_handler(mut handler: chromiumoxide::Handler) {
    tokio::spawn(async move {
        while let Some(ev) = handler.next().await {
            if ev.is_err() {
                break;
            }
        }
    });
}

/// If a Chrome is already running on this profile, return its CDP HTTP endpoint
/// (e.g. "http://127.0.0.1:NNNN"). Chrome writes the live port to
/// `<user-data-dir>/DevToolsActivePort` (first line). We verify it actually
/// responds before trusting it — a stale file from a dead Chrome is common.
pub(crate) async fn running_cdp_endpoint(cfg: &LaunchConfig) -> Option<String> {
    let port_file = cfg.profile_dir.join("DevToolsActivePort");
    let contents = std::fs::read_to_string(&port_file).ok()?;
    let port: u16 = contents.lines().next()?.trim().parse().ok()?;
    let url = format!("http://127.0.0.1:{port}");
    // Probe /json/version — only return the endpoint if Chrome answers.
    let ok = reqwest::Client::new()
        .get(format!("{url}/json/version"))
        .timeout(std::time::Duration::from_secs(2))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false);
    ok.then_some(url)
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
                spawn_handler(handler);
                tracing::info!(%endpoint, "attached to already-running Chrome");
                return Ok(LaunchedChrome { browser });
            }
            Err(e) => {
                tracing::warn!(error = %e, "attach to running Chrome failed; launching fresh");
            }
        }
    }
    launch_fresh(cfg).await
}

/// Launch a brand-new Chrome via chromiumoxide using our flag set.
async fn launch_fresh(cfg: &LaunchConfig) -> Result<LaunchedChrome, BrowserError> {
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
        builder = builder.arg("headless=new");
    } else {
        builder = builder.with_head();
    }
    if let Some(ext) = &cfg.extension_dir {
        builder = builder.extension(ext.display().to_string());
        // Recent Chrome (127+) ignores --load-extension unless this feature
        // kill-switch is set. Without it the extension silently never loads.
        builder = builder.arg("disable-features=DisableLoadExtensionCommandLineSwitch");
    }
    let config = builder
        .build()
        .map_err(|e| BrowserError::Launch(e.to_string()))?;

    let (browser, handler) = Browser::launch(config)
        .await
        .map_err(|e| BrowserError::Launch(e.to_string()))?;
    spawn_handler(handler);
    Ok(LaunchedChrome { browser })
}

/// Owner-only Chrome user-data directory for one isolated launch. The directory
/// and any copied seed data are removed on drop, including after a failed or
/// abandoned preparation.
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
        match std::fs::remove_dir_all(&self.path) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!(kind = ?err.kind(), "temporary chrome profile removal failed");
            }
            _ => {}
        }
    }
}

/// Runtime files Chrome writes into a live profile; copying them would confuse
/// or block the fresh instance.
const SKIPPED_RUNTIME_ENTRIES: [&str; 6] = [
    "SingletonLock",
    "SingletonSocket",
    "SingletonCookie",
    "DevToolsActivePort",
    "LOCK",
    "RunningChromeVersion",
];

fn launch_error(message: impl Into<String>) -> BrowserError {
    BrowserError::Launch(message.into())
}

/// Create an isolated, owner-only profile directory under `temp_root` (or the
/// system temp dir). When `seed_profile` is given it is validated before any
/// destination is created, then copied without runtime artifacts, links or
/// special files. The seed is only read.
pub fn prepare_isolated_profile(
    temp_root: Option<&Path>,
    seed_profile: Option<&Path>,
) -> Result<TempProfileDir, BrowserError> {
    // Unresolved `..` would let a missing component hide a nesting inside the
    // seed from canonicalization, so reject it before anything is created.
    if temp_root.is_some_and(|root| {
        root.components()
            .any(|part| part == std::path::Component::ParentDir)
    }) {
        return Err(launch_error("temporary profile root must not contain `..`"));
    }
    let root = match temp_root {
        Some(root) => root.to_path_buf(),
        None => std::env::temp_dir(),
    };
    let root = canonical_existing(&root);
    let seed = match seed_profile {
        Some(seed) => Some(validate_seed(
            seed,
            &root,
            &chrome_user_data_roots(|key| std::env::var_os(key)),
        )?),
        None => None,
    };
    let guard = create_session_dir(&root)?;
    if let Some(seed) = seed {
        copy_profile_tree(&seed, guard.path())?;
    }
    Ok(guard)
}

/// Everyday Chrome user-data roots on macOS, Linux and Windows, including the
/// release channels and any configured `CHROME_CONFIG_HOME`/`XDG_CONFIG_HOME`.
/// Environment access is injected so the list is testable without mutating
/// process state.
fn chrome_user_data_roots(env: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let non_empty = |key: &str| {
        env(key)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    // Config bases only derive Chrome-specific child names; the bases
    // themselves are shared directories and must stay usable for seeds.
    let mut roots: Vec<PathBuf> = non_empty("CHROME_USER_DATA_DIR").into_iter().collect();
    let mut config_bases: Vec<PathBuf> = ["CHROME_CONFIG_HOME", "XDG_CONFIG_HOME"]
        .iter()
        .filter_map(|key| non_empty(key))
        .collect();
    if let Some(home) = non_empty("HOME") {
        config_bases.push(home.join(".config"));
        let support = home.join("Library/Application Support");
        for channel in [
            "Google/Chrome",
            "Google/Chrome Beta",
            "Google/Chrome Dev",
            "Google/Chrome Canary",
            "Chromium",
        ] {
            roots.push(support.join(channel));
        }
    }
    for base in &config_bases {
        for name in [
            "google-chrome",
            "google-chrome-beta",
            "google-chrome-unstable",
            "google-chrome-canary",
            "chromium",
        ] {
            roots.push(base.join(name));
        }
    }
    if let Some(local) = non_empty("LOCALAPPDATA") {
        for channel in [
            "Google/Chrome",
            "Google/Chrome SxS",
            "Google/Chrome Beta",
            "Google/Chrome Dev",
            "Chromium",
        ] {
            roots.push(local.join(channel).join("User Data"));
        }
    }
    roots
}

/// Canonicalize the longest existing prefix of `path`, so roots that do not
/// exist yet still compare correctly against resolved seed paths.
fn canonical_existing(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };
    let mut existing = absolute.as_path();
    let mut tail = Vec::new();
    loop {
        if let Ok(canonical) = existing.canonicalize() {
            return tail
                .iter()
                .rev()
                .fold(canonical, |acc, part| acc.join(part));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name);
                existing = parent;
            }
            _ => return absolute,
        }
    }
}

/// Reject non-directories, seeds at or below everyday Chrome roots (including
/// through symlinks), and temp roots nested inside the seed. Returns the
/// canonical seed path.
fn validate_seed(
    seed: &Path,
    temp_root: &Path,
    everyday: &[PathBuf],
) -> Result<PathBuf, BrowserError> {
    let is_dir = std::fs::metadata(seed).is_ok_and(|meta| meta.is_dir());
    if !is_dir {
        return Err(launch_error("seed profile must be an existing directory"));
    }
    let seed = canonical_existing(seed);
    if temp_root.starts_with(&seed) {
        return Err(launch_error(
            "temporary profile root must not be inside the seed profile",
        ));
    }
    let protected: Vec<PathBuf> = everyday
        .iter()
        .map(|root| canonical_existing(root))
        .collect();
    if protected.iter().any(|root| seed.starts_with(root)) {
        return Err(launch_error(
            "seed profile is inside an everyday Chrome user-data directory",
        ));
    }
    if protected
        .iter()
        .any(|root| root.exists() && root.starts_with(&seed))
    {
        return Err(launch_error(
            "seed profile contains an everyday Chrome user-data directory",
        ));
    }
    Ok(seed)
}

/// Make a unique, owner-only session directory under `root`. The guard is
/// returned before any copying so failures clean up through its drop.
fn create_session_dir(root: &Path) -> Result<TempProfileDir, BrowserError> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    std::fs::create_dir_all(root).map_err(|err| {
        launch_error(format!(
            "temporary profile root unavailable ({:?})",
            err.kind()
        ))
    })?;
    for _ in 0..16 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = root.join(format!(
            "ocean-chrome-{}-{nanos:x}-{count}",
            std::process::id()
        ));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&path) {
            Ok(()) => return Ok(TempProfileDir { path }),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(launch_error(format!(
                    "temporary profile directory failed ({:?})",
                    err.kind()
                )));
            }
        }
    }
    Err(launch_error(
        "could not allocate a unique temporary profile directory",
    ))
}

fn copy_error(err: std::io::Error) -> BrowserError {
    launch_error(format!("temporary profile copy failed ({:?})", err.kind()))
}

/// Recursively copy regular files and directories. Symlinks (including broken
/// links), sockets, FIFOs and devices are skipped, as are runtime artifacts.
/// Unix walks by descriptor: each entry is opened with `O_NOFOLLOW` and checked
/// on the open handle, so an entry swapped for a link mid-copy is skipped.
#[cfg(unix)]
fn copy_profile_tree(src: &Path, dst: &Path) -> Result<(), BrowserError> {
    use std::os::unix::ffi::OsStrExt;
    let src = std::ffi::CString::new(src.as_os_str().as_bytes())
        .map_err(|_| launch_error("seed profile path contains a NUL byte"))?;
    let (root, _) = open_entry(libc::AT_FDCWD, &src)
        .map_err(copy_error)?
        .filter(|(_, kind)| *kind == libc::S_IFDIR)
        .ok_or_else(|| launch_error("seed profile must be a real directory"))?;
    copy_dir_fd(&root, dst)
}

#[cfg(unix)]
fn copy_dir_fd(dir: &std::os::unix::io::OwnedFd, dst: &Path) -> Result<(), BrowserError> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    let fd = dir.as_raw_fd();
    for name in list_dir_names(fd).map_err(copy_error)? {
        if name
            .to_str()
            .is_ok_and(|name| SKIPPED_RUNTIME_ENTRIES.contains(&name))
        {
            continue;
        }
        let Some((child, kind)) = open_entry(fd, &name).map_err(copy_error)? else {
            continue;
        };
        let to = dst.join(std::ffi::OsStr::from_bytes(name.to_bytes()));
        if kind == libc::S_IFDIR {
            std::fs::create_dir(&to).map_err(copy_error)?;
            copy_dir_fd(&child, &to)?;
        } else {
            let mut from = std::fs::File::from(child);
            let mut out = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&to)
                .map_err(copy_error)?;
            std::io::copy(&mut from, &mut out).map_err(copy_error)?;
        }
    }
    Ok(())
}

/// Open `name` under `dir` without following links or blocking on FIFOs, then
/// confirm on the open handle that it is still the kind classified by stat.
/// `Ok(None)` means the entry is a link, special file, or changed underneath us.
#[cfg(unix)]
fn open_entry(
    dir: std::os::unix::io::RawFd,
    name: &std::ffi::CStr,
) -> std::io::Result<Option<(std::os::unix::io::OwnedFd, libc::mode_t)>> {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::{FromRawFd, OwnedFd};
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `name` is NUL-terminated and `stat` is a valid out-pointer.
    if unsafe { libc::fstatat(dir, name.as_ptr(), &mut stat, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return skip_vanished(std::io::Error::last_os_error());
    }
    let kind = stat.st_mode & libc::S_IFMT;
    if kind != libc::S_IFDIR && kind != libc::S_IFREG {
        return Ok(None);
    }
    let directory = if kind == libc::S_IFDIR {
        libc::O_DIRECTORY
    } else {
        0
    };
    // SAFETY: `name` is NUL-terminated; a non-negative result is owned below.
    let fd = unsafe {
        libc::openat(
            dir,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC | directory,
        )
    };
    if fd < 0 {
        return skip_vanished(std::io::Error::last_os_error());
    }
    // SAFETY: `fd` was just opened and nothing else owns it.
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    let same_entry = meta.dev() == stat.st_dev as u64
        && meta.ino() == stat.st_ino as u64
        && (meta.mode() as libc::mode_t & libc::S_IFMT) == kind;
    if !same_entry {
        return Ok(None);
    }
    Ok(Some((OwnedFd::from(file), kind)))
}

/// Entries that vanished, became links, or are otherwise unopenable without
/// following are skipped; every other error fails the copy.
#[cfg(unix)]
fn skip_vanished<T>(err: std::io::Error) -> std::io::Result<Option<T>> {
    match err.raw_os_error() {
        Some(libc::ENOENT | libc::ELOOP | libc::ENOTDIR) => Ok(None),
        _ => Err(err),
    }
}

#[cfg(unix)]
fn list_dir_names(dir: std::os::unix::io::RawFd) -> std::io::Result<Vec<std::ffi::CString>> {
    // SAFETY: duplicates a valid descriptor; the duplicate is owned below.
    let dup = unsafe { libc::fcntl(dir, libc::F_DUPFD_CLOEXEC, 0) };
    if dup < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `dup` is open and becomes owned by the stream on success.
    let stream = unsafe { libc::fdopendir(dup) };
    if stream.is_null() {
        let err = std::io::Error::last_os_error();
        // SAFETY: `fdopendir` failed, so `dup` is still ours to close.
        unsafe { libc::close(dup) };
        return Err(err);
    }
    let mut names = Vec::new();
    loop {
        // SAFETY: `stream` is a live directory handle from `fdopendir`.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break;
        }
        // SAFETY: readdir returns a NUL-terminated name valid until the next call.
        let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) };
        if !matches!(name.to_bytes(), b"." | b"..") {
            names.push(name.to_owned());
        }
    }
    // SAFETY: closes the stream and its descriptor exactly once.
    unsafe { libc::closedir(stream) };
    Ok(names)
}

#[cfg(not(unix))]
fn copy_profile_tree(src: &Path, dst: &Path) -> Result<(), BrowserError> {
    for entry in std::fs::read_dir(src).map_err(copy_error)? {
        let entry = entry.map_err(copy_error)?;
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|name| SKIPPED_RUNTIME_ENTRIES.contains(&name))
        {
            continue;
        }
        let file_type = entry.file_type().map_err(copy_error)?;
        let (from, to) = (entry.path(), dst.join(&name));
        if file_type.is_dir() {
            std::fs::create_dir(&to).map_err(copy_error)?;
            copy_profile_tree(&from, &to)?;
        } else if file_type.is_file() {
            std::fs::copy(&from, &to).map_err(copy_error)?;
        }
    }
    Ok(())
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
    fn headless_adds_flag() {
        let cfg = LaunchConfig {
            profile_dir: Path::new("/tmp/p").to_path_buf(),
            profile_directory: None,
            extension_dir: None,
            chrome_executable: None,
            headless: true,
            port: 9333,
        };
        let args = cfg.to_args();
        assert!(args.iter().any(|a| a == "--headless=new"));
        assert!(args.iter().any(|a| a == "--remote-debugging-port=9333"));
        assert!(!args.iter().any(|a| a.starts_with("--load-extension")));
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

    /// Chromiumoxide owns a kill-on-drop child from the moment it spawns the
    /// executable. Cancelling Ocean's launch future must therefore terminate a
    /// process that stalls before publishing its DevTools websocket endpoint.
    #[cfg(unix)]
    #[tokio::test]
    async fn cancelled_browser_launch_does_not_orphan_spawned_process() {
        use std::os::unix::fs::PermissionsExt;

        let dir = scratch_dir();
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
        let mut task = AbortTaskOnDrop::new(tokio::spawn(async move { launch(&cfg).await }));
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
        cleanup.disarm();
    }

    #[cfg(unix)]
    const RUNTIME_ARTIFACTS: [&str; 6] = [
        "SingletonLock",
        "SingletonSocket",
        "SingletonCookie",
        "DevToolsActivePort",
        "LOCK",
        "RunningChromeVersion",
    ];

    #[cfg(unix)]
    fn write_file(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().expect("fixture parent"))
            .expect("create fixture dir");
        std::fs::write(path, body).expect("write fixture");
    }

    #[cfg(unix)]
    fn list_tree(root: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("read dir") {
                let path = entry.expect("dir entry").path();
                if path.is_dir() {
                    stack.push(path.clone());
                }
                out.push(path);
            }
        }
        out.sort();
        out
    }

    #[cfg(unix)]
    #[test]
    fn temp_profile_dirs_are_unique_private_and_removed_on_drop() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::fs::canonicalize(scratch_dir()).expect("canonical scratch dir");
        let first = prepare_isolated_profile(Some(&root), None).expect("first profile");
        let second = prepare_isolated_profile(Some(&root), None).expect("second profile");
        assert_ne!(first.path(), second.path());
        assert!(first.path().starts_with(&root));
        let mode = std::fs::metadata(first.path())
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
        let first_path = first.path().to_path_buf();
        drop(first);
        assert!(!first_path.exists());
        assert!(second.path().is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn copies_nested_files_without_mutating_seed() {
        let root = scratch_dir();
        let seed = root.join("seed");
        write_file(&seed.join("Default/Preferences"), "{}");
        write_file(
            &seed.join("Default/Local Storage/leveldb/000003.log"),
            "kept",
        );
        let before = list_tree(&seed);
        let copy =
            prepare_isolated_profile(Some(&root.join("sessions")), Some(&seed)).expect("copy");
        let copied = copy.path().join("Default/Local Storage/leveldb/000003.log");
        assert_eq!(
            std::fs::read_to_string(&copied).expect("copied log"),
            "kept"
        );
        std::fs::write(copy.path().join("Default/Preferences"), "changed").expect("mutate copy");
        std::fs::remove_file(&copied).expect("remove copied log");
        assert_eq!(
            std::fs::read_to_string(seed.join("Default/Preferences")).expect("seed"),
            "{}"
        );
        assert_eq!(list_tree(&seed), before);
        let copy_path = copy.path().to_path_buf();
        drop(copy);
        assert!(!copy_path.exists());
        assert!(seed.join("Default/Preferences").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn skips_runtime_artifacts_links_and_special_files() {
        use std::os::unix::ffi::OsStrExt;
        let root = scratch_dir();
        let seed = root.join("seed");
        write_file(&seed.join("Default/Preferences"), "{}");
        for name in RUNTIME_ARTIFACTS {
            write_file(&seed.join(name), "runtime");
            write_file(&seed.join("Default").join(name), "runtime");
        }
        std::os::unix::fs::symlink(seed.join("Default/Preferences"), seed.join("linked"))
            .expect("symlink");
        std::os::unix::fs::symlink(seed.join("missing"), seed.join("broken"))
            .expect("broken symlink");
        let fifo = std::ffi::CString::new(seed.join("Default/pipe").as_os_str().as_bytes())
            .expect("fifo path");
        assert_eq!(
            unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) },
            0,
            "mkfifo fixture"
        );
        let copy =
            prepare_isolated_profile(Some(&root.join("sessions")), Some(&seed)).expect("copy");
        assert_eq!(
            std::fs::read_to_string(copy.path().join("Default/Preferences")).expect("prefs"),
            "{}"
        );
        for name in RUNTIME_ARTIFACTS {
            assert!(
                !copy.path().join(name).exists(),
                "{name} copied at top level"
            );
            assert!(
                !copy.path().join("Default").join(name).exists(),
                "{name} copied nested"
            );
        }
        for name in ["linked", "broken", "Default/pipe"] {
            assert!(
                std::fs::symlink_metadata(copy.path().join(name)).is_err(),
                "{name} copied"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn invalid_seed_is_rejected_before_creating_destination() {
        let root = scratch_dir();
        let destination = root.join("sessions");
        let file = root.join("not-a-dir");
        std::fs::write(&file, "x").expect("file fixture");
        assert!(prepare_isolated_profile(Some(&destination), Some(&root.join("missing"))).is_err());
        assert!(prepare_isolated_profile(Some(&destination), Some(&file)).is_err());
        assert!(!destination.exists());
    }

    #[cfg(unix)]
    #[test]
    fn everyday_and_configured_chrome_roots_are_rejected() {
        let base = scratch_dir();
        let home = base.join("home");
        let config = base.join("config");
        let local = base.join("local");
        let custom = base.join("custom-user-data");
        let chrome = home.join("Library/Application Support/Google/Chrome");
        let canary = home.join("Library/Application Support/Google/Chrome Canary");
        let configured = config.join("google-chrome");
        let linux_canary = config.join("google-chrome-canary");
        let windows_dev = local.join("Google/Chrome Dev/User Data");
        for dir in [
            chrome.join("Default"),
            canary.clone(),
            configured.join("Default"),
            linux_canary.join("Default"),
            windows_dev.join("Default"),
            custom.join("Default"),
            config.join("ocean-rs/chrome-profile"),
            base.join("elsewhere"),
        ] {
            std::fs::create_dir_all(&dir).expect("profile fixture");
        }
        let alias = base.join("alias");
        std::os::unix::fs::symlink(&chrome, &alias).expect("alias symlink");
        let env = |key: &str| match key {
            "HOME" => Some(home.clone().into_os_string()),
            "CHROME_CONFIG_HOME" => Some(config.clone().into_os_string()),
            "XDG_CONFIG_HOME" => Some(OsString::new()),
            "LOCALAPPDATA" => Some(local.clone().into_os_string()),
            "CHROME_USER_DATA_DIR" => Some(custom.clone().into_os_string()),
            _ => None,
        };
        let roots = chrome_user_data_roots(env);
        assert!(roots.contains(&chrome) && roots.contains(&configured) && roots.contains(&canary));
        assert!(
            roots.contains(&linux_canary)
                && roots.contains(&windows_dev)
                && roots.contains(&custom)
        );
        assert!(!roots.contains(&config));
        assert!(!roots.iter().any(|root| root.as_os_str().is_empty()));
        let temp = canonical_existing(&base.join("sessions"));
        for seed in [
            chrome.clone(),
            chrome.join("Default"),
            alias,
            canary,
            configured.clone(),
            configured.join("Default"),
            linux_canary,
            windows_dev,
            custom,
            home.join("Library/Application Support/Google"),
            home.clone(),
            config.clone(),
        ] {
            assert!(
                validate_seed(&seed, &temp, &roots).is_err(),
                "{} accepted",
                seed.display()
            );
        }
        assert!(validate_seed(&base.join("elsewhere"), &temp, &roots).is_ok());
        assert!(validate_seed(&config.join("ocean-rs/chrome-profile"), &temp, &roots).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn temp_root_inside_seed_is_rejected_without_mutating_seed() {
        let root = scratch_dir();
        let seed = root.join("seed");
        write_file(&seed.join("Default/Preferences"), "{}");
        let before = list_tree(&seed);
        assert!(prepare_isolated_profile(Some(&seed.join("tmp")), Some(&seed)).is_err());
        assert!(prepare_isolated_profile(Some(&seed), Some(&seed)).is_err());
        assert!(!seed.join("tmp").exists());
        assert_eq!(list_tree(&seed), before);
    }

    #[cfg(unix)]
    #[test]
    fn temp_root_with_parent_component_is_rejected_before_creating_anything() {
        let root = scratch_dir();
        let seed = root.join("seed");
        write_file(&seed.join("Default/Preferences"), "{}");
        let before = list_tree(&seed);
        let escaping = root.join("missing/../seed/sessions");
        assert!(prepare_isolated_profile(Some(&escaping), Some(&seed)).is_err());
        assert!(!root.join("missing").exists());
        assert!(!seed.join("sessions").exists());
        assert_eq!(list_tree(&seed), before);
    }

    #[cfg(unix)]
    #[test]
    fn partial_copy_failure_removes_destination() {
        use std::os::unix::fs::PermissionsExt;
        // Root ignores file modes, so the unreadable fixture cannot fail there.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let root = scratch_dir();
        let seed = root.join("seed");
        write_file(&seed.join("Default/a.json"), "{}");
        let locked = seed.join("Default/z.json");
        write_file(&locked, "{}");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
            .expect("chmod fixture");
        let sessions = root.join("sessions");
        assert!(prepare_isolated_profile(Some(&sessions), Some(&seed)).is_err());
        assert_eq!(
            std::fs::read_dir(&sessions).expect("sessions root").count(),
            0
        );
    }
}
