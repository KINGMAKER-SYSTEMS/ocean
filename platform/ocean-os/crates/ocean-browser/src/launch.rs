//! Finding, starting and attaching to Chrome, and the private profiles it runs on.

use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::ffi::{CStr, CString};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::io::{AsRawFd, FromRawFd};

use std::process::Command;
use std::sync::{Mutex, MutexGuard, PoisonError};

use chromiumoxide::browser::Browser;
use chromiumoxide::handler::{viewport::Viewport, HandlerConfig};
use futures::StreamExt;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::error::BrowserError;
use crate::process::{devtools_url, ChromeProcess};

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
    /// The command line Chrome is started with. Pure, unit tested.
    ///
    /// It has none of the usual automation flags: `enable-automation` makes sites
    /// like Google refuse a sign-in, and `disable-sync` signs the profile out.
    pub fn to_args(&self) -> Vec<String> {
        let mut args = vec![
            format!("--user-data-dir={}", self.profile_dir.display()),
            format!("--remote-debugging-port={}", self.port),
            "--no-first-run".to_string(),
            "--no-default-browser-check".to_string(),
            // Hides the navigator.webdriver tell so login flows behave normally.
            "--disable-blink-features=AutomationControlled".to_string(),
        ];
        if let Some(profile) = &self.profile_directory {
            args.push(format!("--profile-directory={profile}"));
        }
        if self.headless {
            args.extend(["--headless=new", "--hide-scrollbars", "--mute-audio"].map(String::from));
        }
        match self.extension_dir.as_ref().filter(|_| !self.headless) {
            Some(ext) => args.extend([
                format!("--load-extension={}", ext.display()),
                // Without this, Chrome 127+ silently ignores --load-extension.
                "--disable-features=DisableLoadExtensionCommandLineSwitch".to_string(),
            ]),
            None => args.push("--disable-extensions".to_string()),
        }
        args
    }

    fn command(&self) -> Result<Command, BrowserError> {
        let program = match &self.chrome_executable {
            Some(program) => program.clone(),
            None => chromiumoxide::detection::default_executable(Default::default())
                .map_err(BrowserError::Launch)?,
        };
        let mut command = Command::new(real_program(&program)?);
        command.args(self.to_args());
        // Locked-down hosts (no user namespaces) cannot start Chrome's sandbox.
        // Off unless the operator or a test sets this. Production launches stay
        // sandboxed.
        if std::env::var_os("OCEAN_BROWSER_NO_SANDBOX").is_some() {
            command.args(["--no-sandbox", "--disable-dev-shm-usage"]);
        }
        Ok(command)
    }
}

/// Chrome looks for its parts next to its real file, so links are followed. A
/// snap is the exception: its link's name says which program it is. On Windows
/// Chrome's sandbox does not take the kind of path that this would give.
fn real_program(program: &Path) -> Result<PathBuf, BrowserError> {
    if cfg!(windows) {
        return Ok(program.to_path_buf());
    }
    let real = program
        .canonicalize()
        .map_err(|error| BrowserError::Launch(format!("{}: {error}", program.display())))?;
    Ok(if real.ends_with("snap") {
        program.to_path_buf()
    } else {
        real
    })
}

/// A Chrome we drive: one we started, or one that runs without us. Closing or
/// dropping it ends the connection and, if we started it, that Chrome.
pub struct LaunchedChrome {
    browser: Browser,
    /// `None` once closed.
    held: Mutex<Option<Held>>,
    /// Closed when a Chrome we started is gone; `None` if we started none.
    ended: Option<watch::Receiver<()>>,
    profile_dir: Option<PathBuf>,
    incoming_dir: Option<PathBuf>,
}

/// Dropped in this order: first the connection, then the process. Every call on
/// the connection fails once the task that keeps it moving is stopped.
struct Held {
    _handler: Task,
    _process: Option<ChromeProcess>,
}

/// A task that stops when this is dropped.
pub(crate) struct Task(pub(crate) JoinHandle<()>);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl LaunchedChrome {
    fn new(
        browser: Browser,
        handler: chromiumoxide::Handler,
        process: Option<ChromeProcess>,
    ) -> Self {
        Self {
            browser,
            ended: process.as_ref().map(ChromeProcess::ended),
            held: Mutex::new(Some(Held {
                _handler: Task(spawn_handler(handler)),
                _process: process,
            })),
            profile_dir: None,
            incoming_dir: None,
        }
    }

    fn held(&self) -> MutexGuard<'_, Option<Held>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The connection, as long as this is not closed.
    pub fn browser(&self) -> Result<&Browser, BrowserError> {
        match *self.held() {
            Some(_) => Ok(&self.browser),
            None => Err(BrowserError::Closed),
        }
    }

    /// The private profile directory of an isolated launch.
    pub fn profile_dir(&self) -> Option<&Path> {
        self.profile_dir.as_deref()
    }

    /// Where an isolated launch lets Chrome write its downloads.
    pub(crate) fn incoming_dir(&self) -> Option<&Path> {
        self.incoming_dir.as_deref()
    }

    /// The DevTools websocket URL of this browser.
    pub fn websocket_address(&self) -> &str {
        self.browser.websocket_address()
    }

    /// End the connection and the Chrome we started, if any. Returns when that
    /// Chrome is gone and its private profile is deleted, for every caller, also
    /// when another one asked first or gave up waiting.
    pub async fn close(&self) {
        drop(self.held().take());
        if let Some(mut ended) = self.ended.clone() {
            let _ = ended.changed().await;
        }
    }
}

/// Spawn the CDP handler-polling task that keeps a Browser making progress.
fn spawn_handler(mut handler: chromiumoxide::Handler) -> JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(ev) = handler.next().await {
            if ev.is_err() {
                break;
            }
        }
    })
}

/// The DevTools websocket URL of the Chrome that runs on this profile. Chrome
/// writes its port and its own socket path to `DevToolsActivePort` there. After
/// Chrome has died the file stays and any program can get the port, so what
/// answers on it must name the same path, which is new for every Chrome.
async fn running_devtools_url(profile_dir: &Path) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Version {
        #[serde(rename = "webSocketDebuggerUrl")]
        url: String,
    }
    let file = std::fs::read_to_string(profile_dir.join("DevToolsActivePort")).ok()?;
    let (port, path) = file.split_once('\n')?;
    let (port, path): (u16, &str) = (port.trim().parse().ok()?, path.trim());
    let version: Version = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .ok()?
        .get(format!("http://127.0.0.1:{port}/json/version"))
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    let answered = reqwest::Url::parse(&version.url).ok()?;
    (path.starts_with("/devtools/browser/") && answered.path() == path)
        .then(|| format!("ws://127.0.0.1:{port}{path}"))
}

async fn attach(profile_dir: &Path) -> Option<(Browser, chromiumoxide::Handler)> {
    let url = running_devtools_url(profile_dir).await?;
    match Browser::connect(&url).await {
        Ok(attached) => {
            tracing::info!("attached to a running Chrome");
            Some(attached)
        }
        Err(error) => {
            tracing::warn!(%error, "could not attach to a running Chrome");
            None
        }
    }
}

/// Attach as a SECOND CDP client to the Chrome already running on
/// `profile_dir`, without owning or launching a process. `None` when that
/// profile has no live DevTools endpoint.
///
/// This is the seam the daemon's `/v1/browser/screencast` + `/v1/browser/input`
/// endpoints use to mirror the agent's live browser: they attach to the SAME
/// Chrome the agent is already driving, never launch their own (a second
/// instance would fight the profile's `SingletonLock` and wouldn't be the page
/// the agent controls). Dropping the returned [`Browser`] closes only the CDP
/// websocket; it does NOT kill the agent's Chrome.
pub async fn attach_running_dir(profile_dir: &Path) -> Option<Browser> {
    let (browser, handler) = attach(profile_dir).await?;
    spawn_handler(handler);
    Some(browser)
}

/// Connect to (attach) or launch Chrome. ATTACH-FIRST: if a Chrome is already
/// alive on this profile we connect to it over CDP rather than launching a
/// second instance (which would fail on the profile's SingletonLock). Only when
/// nothing is running do we launch fresh.
pub async fn launch(cfg: &LaunchConfig) -> Result<LaunchedChrome, BrowserError> {
    match attach(&cfg.profile_dir).await {
        Some((browser, handler)) => Ok(LaunchedChrome::new(browser, handler, None)),
        None => launch_fresh(cfg, Vec::new()).await,
    }
}

/// Start a new Chrome and connect to it. The `private` directories, such as the
/// one it runs on, are deleted with it. When this fails or is dropped half-way,
/// Chrome and those directories go too.
async fn launch_fresh(
    cfg: &LaunchConfig,
    private: Vec<PrivateDir>,
) -> Result<LaunchedChrome, BrowserError> {
    let (process, stderr) = ChromeProcess::start(cfg.command()?, private)?;
    let connected = async {
        let config = HandlerConfig {
            viewport: Some(Viewport::default()),
            ..HandlerConfig::default()
        };
        Browser::connect_with_config(devtools_url(stderr).await?, config)
            .await
            .map_err(|error| BrowserError::Launch(error.to_string()))
    };
    match connected.await {
        Ok((browser, handler)) => Ok(LaunchedChrome::new(browser, handler, Some(process))),
        Err(error) => {
            process.end().await;
            Err(error)
        }
    }
}

/// Launch a brand-new Chrome on a private, freshly created profile directory
/// (see [`prepare_isolated_profile`]). Never attaches to a running Chrome, so
/// two sessions can never share tabs or cookies. `cfg.profile_dir` is ignored.
/// The returned handle owns the profile: closing or dropping it ends Chrome and
/// then removes the directory.
///
/// With `files`, the root of [`crate::chat_folder`], Chrome also gets a private
/// directory there for the downloads that are not complete, and the files that
/// chats have had for too long are deleted.
pub async fn launch_isolated(
    cfg: &LaunchConfig,
    temp_root: Option<&Path>,
    seed_profile: Option<&Path>,
    files: Option<&Path>,
) -> Result<LaunchedChrome, BrowserError> {
    let (root, seed, files) = (
        temp_root.map(Path::to_path_buf),
        seed_profile.map(Path::to_path_buf),
        files.map(Path::to_path_buf),
    );
    // Copying a profile takes a while. If nobody waits any more when it is done,
    // the result is dropped, and the directories with it.
    let private = tokio::task::spawn_blocking(move || {
        let mut private = vec![prepare_isolated_profile(root.as_deref(), seed.as_deref())?];
        if let Some(files) = files {
            crate::files::remove_old_files(&files);
            private.push(crate::files::incoming_dir(&files)?);
        }
        Ok::<_, BrowserError>(private)
    })
    .await
    .map_err(|error| BrowserError::Launch(error.to_string()))??;
    let mut paths = private.iter().map(|dir| dir.path().to_path_buf());
    let (profile_dir, incoming_dir) = (paths.next(), paths.next());
    let cfg = LaunchConfig {
        profile_dir: profile_dir.clone().unwrap_or_default(),
        ..cfg.clone()
    };
    let mut chrome = launch_fresh(&cfg, private).await?;
    (chrome.profile_dir, chrome.incoming_dir) = (profile_dir, incoming_dir);
    Ok(chrome)
}

/// Connect to a Chrome that is already running somewhere else (for example a
/// leased browser-pool container) through its DevTools websocket URL. Owns no
/// process: dropping the handle closes only the websocket.
pub async fn connect(cdp_ws_url: &str) -> Result<LaunchedChrome, BrowserError> {
    let (browser, handler) = Browser::connect(cdp_ws_url)
        .await
        .map_err(|e| BrowserError::Launch(e.to_string()))?;
    let mut chrome = LaunchedChrome::new(browser, handler, None);
    // Learn the tabs that already exist so the first action drives the tab an
    // operator is watching instead of opening a second one. Best effort.
    let _ = chrome.browser.fetch_targets().await;
    Ok(chrome)
}

/// What the name of every private directory starts with. The number of
/// the process that made it follows, see [`crate::remove_leftovers`].
pub(crate) const PROFILE_PREFIX: &str = "ocean-chrome-";

/// Owns a private session directory and removes it recursively on drop.
#[derive(Debug)]
pub struct PrivateDir {
    pub(crate) path: PathBuf,
}

impl PrivateDir {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        // Chrome's helpers can still write for a moment while they are ending.
        for _ in 0..20 {
            match std::fs::remove_dir_all(&self.path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                _ => return,
            }
        }
        tracing::warn!("could not delete a private browser directory");
    }
}

/// Creates a fresh, uniquely named directory under `root` (0700 on Unix).
/// `create_dir` fails when the name exists, so a pre-existing directory is
/// never reused; name collisions are retried with a new suffix.
pub(crate) fn create_session_dir(root: &Path) -> Result<PrivateDir, BrowserError> {
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let root = root.canonicalize().map_err(|e| {
        BrowserError::Launch(format!("could not resolve profile root: {}", e.kind()))
    })?;
    for _ in 0..16 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = root.join(format!(
            "{PROFILE_PREFIX}{}-{nanos:x}-{seq:x}",
            std::process::id()
        ));
        #[cfg(unix)]
        let create_result = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700).create(&path)
        };
        #[cfg(not(unix))]
        let create_result = std::fs::create_dir(&path);

        match create_result {
            Ok(()) => {
                return Ok(PrivateDir { path });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(BrowserError::Launch(format!(
                    "could not create profile directory: {}",
                    e.kind()
                )))
            }
        }
    }
    Err(BrowserError::Launch(
        "could not allocate a unique profile directory".into(),
    ))
}

/// Everyday Chrome user-data roots on macOS, Linux and Windows: platform
/// defaults (including release channels and Chromium) plus configured roots
/// from `CHROME_CONFIG_HOME`, `XDG_CONFIG_HOME` and `LOCALAPPDATA`. `env` is
/// the variable lookup so callers and tests can inject values without
/// touching the process environment.
fn chrome_user_data_roots(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Vec<PathBuf> {
    const MACOS_APP_SUPPORT: &[&str] = &[
        "Google/Chrome",
        "Google/Chrome Beta",
        "Google/Chrome Dev",
        "Google/Chrome Canary",
        "Chromium",
    ];
    const LINUX_CONFIG: &[&str] = &[
        "google-chrome",
        "google-chrome-beta",
        "google-chrome-dev",
        "google-chrome-unstable",
        "chromium",
    ];
    const WINDOWS_LOCAL: &[&str] = &[
        "Google/Chrome",
        "Google/Chrome Beta",
        "Google/Chrome Dev",
        "Google/Chrome SxS",
    ];

    let mut roots: Vec<PathBuf> = Vec::new();
    let mut push = |root: PathBuf| {
        if !roots.contains(&root) {
            roots.push(root);
        }
    };

    if let Some(home) = env("HOME").or_else(|| env("USERPROFILE")) {
        let home = PathBuf::from(home);
        let app_support = home.join("Library").join("Application Support");
        for name in MACOS_APP_SUPPORT {
            push(app_support.join(name));
        }
        let config = home.join(".config");
        for name in LINUX_CONFIG {
            push(config.join(name));
        }
    }
    if let Some(local) = env("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        for name in WINDOWS_LOCAL {
            push(local.join(name).join("User Data"));
        }
    }
    if let Some(xdg) = env("XDG_CONFIG_HOME") {
        let xdg = PathBuf::from(xdg);
        for name in LINUX_CONFIG {
            push(xdg.join(name));
        }
    }
    if let Some(chrome_config) = env("CHROME_CONFIG_HOME") {
        push(PathBuf::from(chrome_config));
    }
    roots
}

/// Canonicalized `path` when it exists, `None` otherwise.
fn canonical_existing(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

/// Resolves `path` through symlinks as far as it exists, keeping the
/// non-existent remainder, so containment checks work for paths whose leaf
/// components do not exist yet.
fn canonical_prefix(path: &Path) -> Option<PathBuf> {
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        if let Ok(canonical) = std::fs::canonicalize(&current) {
            let mut resolved = canonical;
            for part in suffix.iter().rev() {
                resolved = resolved.join(part);
            }
            return Some(resolved);
        }
        let name = current.file_name()?.to_os_string();
        current = current.parent()?.to_path_buf();
        suffix.push(name);
    }
}

/// Validates a seed profile before any destination directory is created or any
/// path is mutated: the seed must be an existing directory, must not be or live
/// under an everyday Chrome user-data root (all three platforms, including
/// release channels and symlink aliases), and the temporary root must not be
/// located inside the seed.
fn validate_seed(seed: &Path, temp_root: &Path) -> Result<(), BrowserError> {
    validate_seed_env(seed, temp_root, |name| std::env::var_os(name))
}

fn validate_seed_env(
    seed: &Path,
    temp_root: &Path,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<(), BrowserError> {
    let meta = std::fs::metadata(seed)
        .map_err(|e| BrowserError::Launch(format!("seed profile is not usable: {}", e.kind())))?;
    if !meta.is_dir() {
        return Err(BrowserError::Launch(
            "seed profile is not a directory".into(),
        ));
    }
    let seed_canonical = canonical_existing(seed)
        .ok_or_else(|| BrowserError::Launch("could not resolve seed profile path".into()))?;

    for root in chrome_user_data_roots(env) {
        let rejected = seed_canonical.starts_with(&root)
            || canonical_existing(&root)
                .is_some_and(|canonical| seed_canonical.starts_with(&canonical));
        if rejected {
            return Err(BrowserError::Launch(
                "seed profile is inside a Chrome user data directory".into(),
            ));
        }
    }

    // The temporary root may not exist yet; resolve what does exist.
    if let Some(temp_canonical) = canonical_prefix(temp_root) {
        if temp_canonical.starts_with(&seed_canonical) {
            return Err(BrowserError::Launch(
                "temporary profile root is inside the seed profile".into(),
            ));
        }
    }
    Ok(())
}

/// Chrome runtime artifacts that a live profile writes and a fresh session
/// must never inherit: a stale singleton lock or devtools port would make the
/// copy fight the seed's Chrome or attach to the wrong instance.
const SKIPPED_SEED_ENTRIES: &[&str] = &[
    "DevToolsActivePort",
    "LOCK",
    "RunningChromeVersion",
    "SingletonCookie",
    "SingletonLock",
    "SingletonSocket",
];

/// Wraps a seed-copy failure. `io::Error`'s Display is stable system text (an
/// errno string) and carries no paths or credentials.
fn copy_error(context: &str, error: &std::io::Error) -> BrowserError {
    // io::Error's Display already carries the errno ("… (os error 2)"), which
    // `vanish_from_copy_error` reads back; it is stable system text with no
    // paths or credentials.
    BrowserError::Launch(format!("could not copy seed profile {context}: {error}"))
}

/// mode_t-typed file-type mask so the comparisons compile identically where
/// `libc` types `st_mode` as `u16` (macOS) or `u32` (Linux).
#[cfg(unix)]
const SEED_MODE_TYPE_MASK: libc::mode_t = libc::S_IFMT as libc::mode_t;

/// Copies the validated seed profile into the fresh destination directory.
/// Only regular files and directories move: Chrome runtime artifacts, sockets,
/// FIFOs and symlinks (including broken links) are skipped, so the copy can
/// never drag in live handles or follow links out of the seed. Source entries
/// open read-only and every destination file is created new; the seed is
/// never written to.
#[cfg(unix)]
fn copy_profile_tree(src: &Path, dst: &Path) -> Result<(), BrowserError> {
    let source = CString::new(src.as_os_str().as_bytes())
        .map_err(|_| BrowserError::Launch("seed profile path contains an embedded NUL".into()))?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW;
    let root = open_entry(libc::AT_FDCWD, &source, flags)?;
    copy_dir_fd(&root, dst)
}

/// Recursively copies one open seed directory (the caller keeps `src_fd`
/// open) into the existing destination directory `dst`.
#[cfg(unix)]
fn copy_dir_fd(src_fd: &std::fs::File, dst: &Path) -> Result<(), BrowserError> {
    use std::os::unix::fs::DirBuilderExt;

    for name in list_dir_names(src_fd.as_raw_fd())? {
        if SKIPPED_SEED_ENTRIES
            .iter()
            .any(|skipped| skipped.as_bytes() == name.as_bytes())
        {
            continue;
        }
        let stat = match fstat_entry(src_fd.as_raw_fd(), &name) {
            Ok(stat) => stat,
            Err(ref error) if skip_vanished_open(error) => continue,
            Err(error) => return Err(copy_error("could not inspect a seed entry", &error)),
        };
        let kind = stat.st_mode & SEED_MODE_TYPE_MASK;
        if kind == libc::S_IFDIR as libc::mode_t {
            let child_dst = dst.join(os_name(&name));
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700);
            builder
                .create(&child_dst)
                .map_err(|error| copy_error("could not create a profile directory", &error))?;
            let child_flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW;
            let child = match open_entry(src_fd.as_raw_fd(), &name, child_flags) {
                Ok(child) => child,
                Err(ref error)
                    if error
                        .to_string()
                        .contains("could not open a seed entry: No such file") =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            };
            copy_dir_fd(&child, &child_dst)?;
        } else if kind == libc::S_IFREG as libc::mode_t {
            copy_regular_file(src_fd.as_raw_fd(), &name, dst)?;
        }
        // Sockets, FIFOs, devices and symlinked entries (never followed) stay
        // behind: live endpoints must never be copied into a new session.
    }
    Ok(())
}

/// Opens `name` relative to `parent_fd` — fd-relative, so traversal cannot be
/// redirected by renamed ancestors — with the caller's flags (pass
/// `O_NOFOLLOW`/`O_DIRECTORY` as needed). `O_CLOEXEC` is always added and the
/// returned descriptor is owned by the caller.
#[cfg(unix)]
fn open_entry(
    parent_fd: libc::c_int,
    name: &CStr,
    flags: libc::c_int,
) -> Result<std::fs::File, BrowserError> {
    let io_result = || -> Result<std::fs::File, std::io::Error> {
        loop {
            // SAFETY: `name` is NUL-terminated for the duration of the call and
            // the returned descriptor (or -1) is owned by this function.
            let fd = unsafe { libc::openat(parent_fd, name.as_ptr(), flags | libc::O_CLOEXEC) };
            if fd >= 0 {
                // SAFETY: `fd` is a freshly opened descriptor owned exclusively here.
                return Ok(unsafe { std::fs::File::from_raw_fd(fd) });
            }
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(error);
        }
    };
    io_result().map_err(|error| copy_error("could not open a seed entry", &error))
}

/// `fstatat` with `AT_SYMLINK_NOFOLLOW`: the entry's own type, so a symlink
/// is reported as a link and never followed.
#[cfg(unix)]
fn fstat_entry(parent_fd: libc::c_int, name: &CStr) -> Result<libc::stat, std::io::Error> {
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `parent_fd` is an open descriptor owned by the caller and
    // `stat` is a valid, correctly sized output buffer.
    if unsafe {
        libc::fstatat(
            parent_fd,
            name.as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } == 0
    {
        Ok(stat)
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Snapshots the entry names of an open directory. The descriptor is
/// duplicated for `fdopendir` because it takes ownership of the stream's
/// descriptor, while the caller keeps opening children relative to the
/// original.
#[cfg(unix)]
fn list_dir_names(dir_fd: libc::c_int) -> Result<Vec<CString>, BrowserError> {
    // SAFETY: `dir_fd` is an open descriptor owned by the caller; `dup`
    // yields an independent descriptor or -1.
    let duplicate = unsafe { libc::dup(dir_fd) };
    if duplicate < 0 {
        let error = std::io::Error::last_os_error();
        return Err(copy_error("could not list a seed directory", &error));
    }
    // SAFETY: `duplicate` is a freshly duped directory descriptor; fdopendir
    // takes ownership and `closedir` releases it on every return path.
    let stream = unsafe { libc::fdopendir(duplicate) };
    if stream.is_null() {
        let error = std::io::Error::last_os_error();
        // SAFETY: fdopendir failed, so the duplicated descriptor is still ours.
        unsafe { libc::close(duplicate) };
        return Err(copy_error("could not list a seed directory", &error));
    }
    let mut names = Vec::new();
    loop {
        // SAFETY: `stream` is a valid directory stream; readdir returns NULL
        // at the end of the stream.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break;
        }
        // SAFETY: `dirent::d_name` is NUL-terminated while the stream is open.
        let raw_name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if raw_name.to_bytes() == b"." || raw_name.to_bytes() == b".." {
            continue;
        }
        match CString::new(raw_name.to_bytes()) {
            Ok(name) => names.push(name),
            Err(_) => {
                // SAFETY: closing the stream this function created.
                unsafe { libc::closedir(stream) };
                return Err(BrowserError::Launch(
                    "could not copy a seed entry whose name contains a NUL".into(),
                ));
            }
        }
    }
    // SAFETY: `stream` came from fdopendir and is closed exactly once.
    if unsafe { libc::closedir(stream) } != 0 {
        let error = std::io::Error::last_os_error();
        return Err(copy_error(
            "could not finish listing a seed directory",
            &error,
        ));
    }
    Ok(names)
}

/// Copies one regular seed file next to `dst_dir` under the same name. The
/// destination is created with `create_new`, so an existing file can never be
/// opened for writing and nothing outside the fresh session is touched.
#[cfg(unix)]
fn copy_regular_file(
    parent_fd: libc::c_int,
    name: &CStr,
    dst_dir: &Path,
) -> Result<(), BrowserError> {
    let mut source = match open_entry(parent_fd, name, libc::O_RDONLY | libc::O_NOFOLLOW) {
        Ok(source) => source,
        // A source the seed already deleted (ENOENT) is simply absent from the
        // copy; every other open failure — EACCES, EIO, EPERM — aborts it.
        Err(ref error) if vanish_from_copy_error(error) => {
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let destination_path = dst_dir.join(os_name(name));
    let mut destination = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&destination_path)
    }
    .map_err(|error| copy_error("could not create a profile file", &error))?;
    std::io::copy(&mut source, &mut destination)
        .map_err(|error| copy_error("could not copy a profile file", &error))?;
    Ok(())
}

/// The dirent name as an `OsString` for destination path joins.
#[cfg(unix)]
fn os_name(name: &CStr) -> std::ffi::OsString {
    std::ffi::OsStr::from_bytes(name.to_bytes()).to_os_string()
}

/// Checks the wrapped errno inside a `copy_error` message (io::Error's
/// Display already ends in "os error N"). Only vanish codes pass; the copy
/// aborts on everything else. Returns false when the text carries no errno.
#[cfg(unix)]
fn vanish_from_copy_error(error: &BrowserError) -> bool {
    let text = error.to_string();
    let index = match text.rfind("(os error ") {
        Some(index) => index + "(os error ".len(),
        None => return false,
    };
    let digits: String = text[index..]
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .collect();
    let code: i32 = digits.parse().unwrap_or(0);
    matches!(code, libc::ENOENT | libc::ENOTDIR)
}

/// A seed entry that Chrome deletes between listing and opening is treated as
/// simply absent from the copy; anything else aborts the copy.
#[cfg(unix)]
fn skip_vanished_open(error: &std::io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::ENOENT) | Some(libc::ENOTDIR)
    )
}

/// Portable fallback with the same contract as the Unix traversal: regular
/// files and directories only, runtime artifacts and every other entry type
/// skipped.
#[cfg(not(unix))]
fn copy_profile_tree(src: &Path, dst: &Path) -> Result<(), BrowserError> {
    copy_directory_fallback(src, dst)
}

#[cfg(not(unix))]
fn copy_directory_fallback(src: &Path, dst: &Path) -> Result<(), BrowserError> {
    let entries = std::fs::read_dir(src)
        .map_err(|error| copy_error("could not list a seed directory", &error))?;
    for entry in entries {
        let entry = entry.map_err(|error| copy_error("could not list a seed directory", &error))?;
        let name = entry.file_name();
        if SKIPPED_SEED_ENTRIES
            .iter()
            .any(|skipped| std::ffi::OsStr::new(skipped) == name.as_os_str())
        {
            continue;
        }
        let file_type = entry
            .file_type()
            .map_err(|error| copy_error("could not inspect a seed entry", &error))?;
        let child_src = src.join(&name);
        let child_dst = dst.join(&name);
        if file_type.is_dir() {
            std::fs::create_dir(&child_dst)
                .map_err(|error| copy_error("could not create a profile directory", &error))?;
            copy_directory_fallback(&child_src, &child_dst)?;
        } else if file_type.is_file() {
            let mut source = std::fs::File::open(&child_src)
                .map_err(|error| copy_error("could not open a seed entry", &error))?;
            let mut destination = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&child_dst)
                .map_err(|error| copy_error("could not create a profile file", &error))?;
            std::io::copy(&mut source, &mut destination)
                .map_err(|error| copy_error("could not copy a profile file", &error))?;
        }
        // Symlinks and every other entry type stay behind.
    }
    Ok(())
}

/// Prepares an isolated Chrome profile directory under `temp_root` (or the
/// system temp dir). An optional seed profile is validated before the
/// destination is created: it must be an existing directory outside every
/// everyday Chrome user-data root (macOS, Linux and Windows defaults plus
/// configured roots, release channels and symlink aliases), and the temporary
/// root must not be located inside the seed. The validated seed is then
/// copied recursively into the fresh directory (see [`copy_profile_tree`]):
/// the seed is only ever read, runtime artifacts and special files are
/// skipped, and a copy that fails partway drops the destination guard so no
/// partial profile survives.
pub fn prepare_isolated_profile(
    temp_root: Option<&Path>,
    seed_profile: Option<&Path>,
) -> Result<PrivateDir, BrowserError> {
    let root = match temp_root {
        Some(root) => root.to_path_buf(),
        None => std::env::temp_dir(),
    };
    if let Some(seed) = seed_profile {
        // Validation happens before `create_session_dir` so a rejected seed
        // never leaves a destination directory behind.
        validate_seed(seed, &root)?;
    }
    let dir = create_session_dir(&root)?;
    if let Some(seed) = seed_profile {
        if let Err(error) = copy_profile_tree(seed, dir.path()) {
            // Dropping the guard removes the partial destination; a failed
            // copy never leaves session state behind.
            drop(dir);
            return Err(error);
        }
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_root(tag: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("ocean-browser-test-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn session_dirs_are_unique_and_under_root() {
        let root = scratch_root("unique");
        let a = create_session_dir(&root).unwrap();
        let b = create_session_dir(&root).unwrap();
        assert_ne!(a.path(), b.path());
        let expected_root = root.canonicalize().unwrap();
        assert!(a.path().starts_with(&expected_root) && a.path().is_dir());
        assert!(b.path().starts_with(&expected_root) && b.path().is_dir());
        drop((a, b));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn drop_removes_directory_with_contents() {
        let root = scratch_root("drop");
        let dir = create_session_dir(&root).unwrap();
        let path = dir.path().to_path_buf();
        std::fs::create_dir(path.join("Default")).unwrap();
        std::fs::write(path.join("Default").join("Cookies"), b"x").unwrap();
        drop(dir);
        assert!(!path.exists());
        assert!(root.is_dir());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn relative_root_cleanup_runs_in_isolated_process() {
        let cwd = scratch_root("relative-process");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "launch::tests::relative_root_cleanup_helper",
                "--nocapture",
            ])
            .current_dir(&cwd)
            .env("OCEAN_RELATIVE_CLEANUP_HELPER", "1")
            .status()
            .unwrap();
        assert!(status.success());
        assert!(!cwd.join("relative-root").exists());
        std::fs::remove_dir_all(cwd).unwrap();
    }

    #[test]
    fn relative_root_cleanup_helper() {
        if std::env::var_os("OCEAN_RELATIVE_CLEANUP_HELPER").is_none() {
            return;
        }
        let root = Path::new("relative-root");
        assert!(root.is_relative());
        std::fs::create_dir(root).unwrap();
        let dir = create_session_dir(root).unwrap();
        let path = dir.path().to_path_buf();
        drop(dir);
        assert!(!path.exists());
        std::fs::remove_dir(root).unwrap();
    }

    #[tokio::test]
    async fn failed_isolated_launch_leaves_no_profile_behind() {
        let root = scratch_root("isolated-fail");
        let cfg = LaunchConfig {
            profile_dir: PathBuf::new(),
            profile_directory: None,
            extension_dir: None,
            chrome_executable: Some(root.join("no-such-browser")),
            headless: true,
            port: 0,
        };
        assert!(launch_isolated(&cfg, Some(&root), None, Some(&root))
            .await
            .is_err());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn session_dir_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch_root("perm");
        let dir = create_session_dir(&root).unwrap();
        let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        drop(dir);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn prepare_isolated_profile_without_seed_returns_empty_dir() {
        let root = scratch_root("prepare");
        let dir = prepare_isolated_profile(Some(&root), None).unwrap();
        let expected_root = root.canonicalize().unwrap();
        assert!(dir.path().starts_with(&expected_root));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        drop(dir);
        let default = prepare_isolated_profile(None, None).unwrap();
        let expected_temp = std::env::temp_dir().canonicalize().unwrap();
        assert!(default.path().starts_with(expected_temp));
        drop(default);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Scratch-based coverage of the public entry point: every session it
    /// hands out is unique, private (0700) and carries the copied seed tree.
    #[cfg(unix)]
    #[test]
    fn prepare_isolated_profile_sessions_are_unique_and_private() {
        use std::os::unix::fs::PermissionsExt;

        let root = scratch_dir();
        let seed = root.join("seed");
        seed_file(&seed.join("Default/Preferences"), b"{}");
        let a = prepare_isolated_profile(Some(&root), Some(&seed)).unwrap();
        let b = prepare_isolated_profile(Some(&root), Some(&seed)).unwrap();
        assert_ne!(a.path(), b.path());
        let expected_root = root.canonicalize().unwrap();
        for dir in [&a, &b] {
            assert!(dir.path().starts_with(&expected_root) && dir.path().is_dir());
            let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
            assert_eq!(
                std::fs::read(dir.path().join("Default/Preferences")).unwrap(),
                b"{}"
            );
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Dropping the returned guard removes the session directory, contents
    /// included, while the scratch root itself survives.
    #[cfg(unix)]
    #[test]
    fn prepare_isolated_profile_drop_removes_directory() {
        let root = scratch_dir();
        let seed = root.join("seed");
        seed_file(&seed.join("Default/Preferences"), b"{}");
        let dir = prepare_isolated_profile(Some(&root), Some(&seed)).unwrap();
        let path = dir.path().to_path_buf();
        std::fs::write(path.join("session-state"), b"live").unwrap();
        drop(dir);
        assert!(!path.exists());
        assert!(root.is_dir());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A seed copy that fails partway removes the destination and leaves the
    /// seed byte-for-byte intact.
    #[cfg(unix)]
    #[test]
    fn prepare_isolated_profile_seed_error_cleans_up() {
        use std::os::unix::fs::PermissionsExt;

        let root = scratch_dir();
        let seed = root.join("seed");
        seed_file(&seed.join("readable"), b"ok");
        seed_file(&seed.join("Default/locked"), b"secret");
        let locked = seed.join("Default/locked");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // A privileged process ignores the mode bit; the forced error is only
        // provable for ordinary users.
        if std::fs::read(&locked).is_ok() {
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
            std::fs::remove_dir_all(&root).unwrap();
            return;
        }
        let error = prepare_isolated_profile(Some(&root), Some(&seed)).unwrap_err();
        assert!(error.to_string().contains("could not copy seed profile"));
        // The guard was dropped mid-copy: only the seed itself remains under
        // the scratch root, and its contents are unchanged.
        let remaining = std::fs::read_dir(&root)
            .unwrap()
            .flat_map(Result::ok)
            .count();
        assert_eq!(remaining, 1);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(std::fs::read(seed.join("readable")).unwrap(), b"ok");
        assert_eq!(std::fs::read(&locked).unwrap(), b"secret");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn validate_seed_rejects_missing_and_file_paths() {
        let root = scratch_root("seed-missing");
        let missing = root.join("does-not-exist");
        let err = validate_seed(&missing, &root).unwrap_err();
        assert!(err.to_string().contains("not usable"));

        let file = root.join("a-file");
        std::fs::write(&file, b"x").unwrap();
        let err = validate_seed(&file, &root).unwrap_err();
        assert!(err.to_string().contains("not a directory"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn validate_seed_rejects_everyday_chrome_roots() {
        let home = scratch_root("seed-home");
        // macOS default, a release channel and a Linux default.
        let macos = home
            .join("Library")
            .join("Application Support")
            .join("Google")
            .join("Chrome");
        let channel = home
            .join("Library")
            .join("Application Support")
            .join("Google")
            .join("Chrome Canary");
        let linux = home.join(".config").join("google-chrome");
        for dir in [&macos, &channel, &linux] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let temp_root = scratch_root("seed-root-reject");
        let lookup = |name: &str| match name {
            "HOME" => Some(home.clone().into_os_string()),
            _ => None,
        };
        for seed in [&macos, &channel, &linux] {
            let err = validate_seed_env(seed, &temp_root, lookup).unwrap_err();
            assert!(err.to_string().contains("user data"));
            // A descendant of the everyday root is rejected too.
            let child = seed.join("Default");
            std::fs::create_dir_all(&child).unwrap();
            let err = validate_seed_env(&child, &temp_root, lookup).unwrap_err();
            assert!(err.to_string().contains("user data"));
        }
        // A sibling of the root that is not an ancestor prefix is accepted.
        let sibling = home
            .join("Library")
            .join("Application Support")
            .join("Ocean");
        std::fs::create_dir_all(&sibling).unwrap();
        assert!(validate_seed_env(&sibling, &temp_root, lookup).is_ok());
        std::fs::remove_dir_all(&home).unwrap();
        std::fs::remove_dir_all(&temp_root).unwrap();
    }

    #[test]
    fn validate_seed_rejects_configured_roots_and_symlink_alias() {
        let home = scratch_root("seed-configured-home");
        let xdg = scratch_root("seed-xdg");
        let chrome_config = scratch_root("seed-chrome-config");
        let localappdata = scratch_root("seed-localappdata");
        let xdg_seed = xdg.join("chromium");
        let chrome_seed = chrome_config.join("profile");
        let windows_seed = localappdata.join("Google").join("Chrome").join("User Data");
        for dir in [&xdg_seed, &chrome_seed, &windows_seed] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let temp_root = scratch_root("seed-configured-root");

        let lookup = |name: &str| match name {
            "CHROME_CONFIG_HOME" => Some(chrome_config.clone().into_os_string()),
            "XDG_CONFIG_HOME" => Some(xdg.clone().into_os_string()),
            "LOCALAPPDATA" => Some(localappdata.clone().into_os_string()),
            _ => None,
        };
        for seed in [&xdg_seed, &chrome_seed, &windows_seed] {
            let err = validate_seed_env(seed, &temp_root, lookup).unwrap_err();
            assert!(err.to_string().contains("user data"));
        }

        // A symlink pointing at an everyday root must be rejected too.
        let alias = home.join("chrome-alias");
        std::os::unix::fs::symlink(&xdg_seed, &alias).unwrap();
        let err = validate_seed_env(&alias, &temp_root, lookup).unwrap_err();
        assert!(err.to_string().contains("user data"));

        std::fs::remove_dir_all(&home).unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();
        std::fs::remove_dir_all(&chrome_config).unwrap();
        std::fs::remove_dir_all(&localappdata).unwrap();
        std::fs::remove_dir_all(&temp_root).unwrap();
    }

    #[test]
    fn validate_seed_rejects_temp_root_inside_seed() {
        let root = scratch_root("seed-nested");
        let seed = root.join("seed");
        let nested_root = seed.join("temp");
        std::fs::create_dir_all(&nested_root).unwrap();
        let err = validate_seed(&seed, &nested_root).unwrap_err();
        assert!(err.to_string().contains("inside the seed"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn prepare_seed_rejection_runs_in_isolated_process() {
        let cwd = scratch_root("prepare-seed-process");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "launch::tests::prepare_seed_rejection_helper",
                "--nocapture",
            ])
            .current_dir(&cwd)
            .env("OCEAN_PREPARE_SEED_HELPER", "1")
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::remove_dir_all(cwd).unwrap();
    }

    #[test]
    fn prepare_seed_rejection_helper() {
        if std::env::var_os("OCEAN_PREPARE_SEED_HELPER").is_none() {
            return;
        }
        let home = scratch_root("helper-home");
        let xdg = scratch_root("helper-xdg");
        let seed = xdg.join("chromium");
        std::fs::create_dir_all(&seed).unwrap();
        let temp_root = scratch_root("helper-temp-root");

        // The configured root is injected through the process environment so
        // the public entry point rejects a seed under it.
        std::env::set_var("XDG_CONFIG_HOME", &xdg);
        let err = prepare_isolated_profile(Some(&temp_root), Some(&seed)).unwrap_err();
        assert!(err.to_string().contains("user data"));
        // Validation runs before any destination directory is created.
        assert_eq!(std::fs::read_dir(&temp_root).unwrap().count(), 0);
        std::env::remove_var("XDG_CONFIG_HOME");

        // A missing seed is rejected before any destination exists too.
        let missing = temp_root.join("nope");
        let err = prepare_isolated_profile(Some(&temp_root), Some(&missing)).unwrap_err();
        assert!(err.to_string().contains("not usable"));
        assert_eq!(std::fs::read_dir(&temp_root).unwrap().count(), 0);

        std::fs::remove_dir_all(&home).unwrap();
        std::fs::remove_dir_all(&xdg).unwrap();
        std::fs::remove_dir_all(&temp_root).unwrap();
    }

    fn seed_file(path: &Path, contents: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, contents).unwrap();
    }

    /// Every seed entry as `relative path -> kind, length, checksum and
    /// mtime`, so a copy that touched the seed drifts this snapshot.
    fn seed_snapshot(root: &Path) -> std::collections::BTreeMap<String, String> {
        fn walk(dir: &Path, prefix: &str, out: &mut std::collections::BTreeMap<String, String>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let rel = format!("{prefix}/{}", entry.file_name().to_string_lossy());
                let meta = entry.metadata().unwrap();
                let value = if meta.file_type().is_symlink() {
                    format!(
                        "symlink {:?}",
                        std::fs::read_link(entry.path())
                            .map(|target| target.to_string_lossy().into_owned())
                    )
                } else if meta.is_dir() {
                    walk(&entry.path(), &rel, out);
                    "dir".to_string()
                } else if meta.is_file() {
                    let bytes = std::fs::read(entry.path()).unwrap();
                    let checksum: u64 = bytes.iter().map(|&byte| u64::from(byte)).sum();
                    format!("file len {} sum {checksum}", meta.len())
                } else {
                    "special".to_string()
                };
                let mtime = meta
                    .modified()
                    .unwrap()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos();
                out.insert(rel, format!("{value} at {mtime}"));
            }
        }
        let mut out = std::collections::BTreeMap::new();
        walk(root, "", &mut out);
        out
    }

    #[test]
    fn copy_profile_tree_copies_nested_regular_files() {
        let root = scratch_root("copy-nested");
        let seed = root.join("seed");
        let dst = root.join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        seed_file(&seed.join("a.txt"), b"alpha");
        seed_file(&seed.join("Default/Preferences"), b"{}");
        seed_file(&seed.join("Default/Network/Cookies"), b"cookie-bytes");
        copy_profile_tree(&seed, &dst).unwrap();
        assert_eq!(std::fs::read(dst.join("a.txt")).unwrap(), b"alpha");
        assert_eq!(
            std::fs::read(dst.join("Default/Preferences")).unwrap(),
            b"{}"
        );
        assert_eq!(
            std::fs::read(dst.join("Default/Network/Cookies")).unwrap(),
            b"cookie-bytes"
        );
        // The copy is one-way: destination writes never reach the seed.
        std::fs::write(dst.join("session-only"), b"fresh").unwrap();
        assert!(!seed.join("session-only").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn copy_profile_tree_leaves_the_seed_untouched() {
        let root = scratch_root("copy-immutable");
        let seed = root.join("seed");
        seed_file(&seed.join("Local State"), b"state");
        seed_file(&seed.join("Default/Preferences"), b"{}");
        seed_file(&seed.join("Default/History"), b"history-bytes");
        let before = seed_snapshot(&seed);
        let dst = root.join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        copy_profile_tree(&seed, &dst).unwrap();
        // Checksums and mtimes: a copy that wrote to or re-timed the seed
        // would drift this snapshot.
        assert_eq!(seed_snapshot(&seed), before);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn copy_profile_tree_skips_runtime_artifacts_and_special_files() {
        let root = scratch_root("copy-skip");
        let seed = root.join("seed");
        let dst = root.join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        seed_file(&seed.join("Default/Preferences"), b"{}");
        // Runtime artifacts, by name, regardless of what they are on disk.
        seed_file(&seed.join("SingletonCookie"), b"cookie");
        seed_file(&seed.join("DevToolsActivePort"), b"9222\n");
        seed_file(&seed.join("LOCK"), b"lock");
        seed_file(&seed.join("RunningChromeVersion"), b"141.0.0.0");
        // A broken link and a link to a real seed file must both be skipped
        // without being followed.
        std::os::unix::fs::symlink("no-such-target", seed.join("SingletonLock").as_path()).unwrap();
        std::os::unix::fs::symlink(
            "Default/Preferences",
            seed.join("SingletonSocket").as_path(),
        )
        .unwrap();
        std::os::unix::fs::symlink("Default/Preferences", seed.join("linked-file").as_path())
            .unwrap();
        let fifo = seed.join("feature-fifo");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success(),
            "mkfifo must create the special-file fixture"
        );

        copy_profile_tree(&seed, &dst).unwrap();

        assert_eq!(
            std::fs::read(dst.join("Default/Preferences")).unwrap(),
            b"{}"
        );
        for skipped in [
            "SingletonLock",
            "SingletonSocket",
            "SingletonCookie",
            "DevToolsActivePort",
            "LOCK",
            "RunningChromeVersion",
            "linked-file",
            "feature-fifo",
        ] {
            // symlink_metadata sees even a broken link left behind.
            assert!(
                dst.join(skipped).symlink_metadata().is_err(),
                "{skipped} must not be copied"
            );
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn failed_seed_copy_removes_the_partial_destination() {
        use std::os::unix::fs::PermissionsExt;

        let root = scratch_root("copy-fail");
        let seed = root.join("seed");
        seed_file(&seed.join("readable"), b"ok");
        seed_file(&seed.join("Default/locked"), b"secret");
        let locked = seed.join("Default/locked");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // A privileged process ignores the mode bit; the forced error is only
        // provable for ordinary users.
        if std::fs::read(&locked).is_ok() {
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
            std::fs::remove_dir_all(&root).unwrap();
            return;
        }
        let error = prepare_isolated_profile(Some(&root), Some(&seed)).unwrap_err();
        assert!(error.to_string().contains("could not copy seed profile"));
        // The guard was dropped mid-copy: nothing but the seed itself remains
        // under the temporary root.
        assert_eq!(
            std::fs::read_dir(&root)
                .unwrap()
                .flat_map(Result::ok)
                .count(),
            1
        );
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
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
    fn headless_adds_flag_and_never_loads_an_extension() {
        let cfg = LaunchConfig {
            profile_dir: Path::new("/tmp/p").to_path_buf(),
            profile_directory: None,
            extension_dir: Some(Path::new("/tmp/ocean-ext").to_path_buf()),
            chrome_executable: None,
            headless: true,
            port: 9333,
        };
        let args = cfg.to_args();
        assert!(args.iter().any(|a| a == "--headless=new"));
        assert!(args.iter().any(|a| a == "--remote-debugging-port=9333"));
        assert!(args.iter().any(|a| a == "--disable-extensions"));
        assert!(!args.iter().any(|a| a.contains("load-extension")));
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
}
