//! Who is signed in to this proxy, and when sign-in pauses.
//!
//! Wrong passwords are counted across every request, not per peer address:
//! requests that arrive through a tunnel all share one. A browser that has
//! signed in before is counted on its own, so wrong passwords from anywhere
//! else never pause it.
//!
//! The state lives in one private file beside the session secret, so a restart
//! keeps the count and the sessions. Tokens are stored only as digests. One
//! running proxy owns the file; any other keeps its own state in memory.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{create_session_secret_file, read_mode_0600_secret, SESSION_MAX_AGE_SECONDS};

/// Wrong passwords in a row before sign-in pauses.
const PAUSE_AFTER: u32 = 5;
/// The first pause. Each further failure doubles it, up to `MAX_PAUSE_SECONDS`.
const FIRST_PAUSE_SECONDS: u64 = 30;
const MAX_PAUSE_SECONDS: u64 = 15 * 60;
/// This long without a failure starts a new count.
const QUIET_SECONDS: u64 = 60 * 60 * 24;
/// Browsers remembered as having signed in; the longest unused is forgotten.
const MAX_KNOWN_BROWSERS: usize = 64;
/// How long a starting proxy waits for the one it replaces to finish exiting.
const OWNER_EXIT_WAIT: Duration = Duration::from_secs(1);

/// Seconds since the Unix epoch. Tests supply their own.
pub(super) type Clock = Box<dyn Fn() -> u64 + Send + Sync>;

pub(super) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// What became of one presented password.
pub(super) enum Attempt {
    Accepted,
    Wrong,
    /// Refused without looking at the password; try again in `seconds`.
    Paused {
        seconds: u64,
    },
}

#[derive(Default, Serialize, Deserialize)]
struct Attempts {
    failures: u32,
    paused_until: u64,
    /// Missing from files saved before it was recorded.
    #[serde(default)]
    last_failure: u64,
}

impl Attempts {
    /// Length of the pause the current run of failures has earned.
    fn pause_seconds(&self) -> u64 {
        match self.failures.checked_sub(PAUSE_AFTER) {
            None => 0,
            Some(further) => (FIRST_PAUSE_SECONDS << further.min(5)).min(MAX_PAUSE_SECONDS),
        }
    }

    fn paused_for(&mut self, now: u64) -> Option<u64> {
        // If the clock was set back, the pause still ends within its length.
        self.paused_until = self.paused_until.min(now + self.pause_seconds());
        let seconds = self.paused_until.saturating_sub(now);
        (seconds > 0).then_some(seconds)
    }

    fn fail(&mut self, now: u64) {
        if now.abs_diff(self.last_failure) >= QUIET_SECONDS {
            self.failures = 0;
        }
        self.failures = self.failures.saturating_add(1);
        self.paused_until = now + self.pause_seconds();
        self.last_failure = now;
    }
}

#[derive(Serialize, Deserialize)]
struct KnownBrowser {
    digest: String,
    attempts: Attempts,
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    /// Digest of the login this state belongs to.
    login: String,
    /// Attempts from every browser that is not in `browsers`.
    attempts: Attempts,
    /// Session token digest to expiry.
    sessions: BTreeMap<String, u64>,
    /// Browsers that have signed in, least recent first.
    browsers: Vec<KnownBrowser>,
}

impl Stored {
    fn known_browser(&self, token: Option<&str>) -> Option<usize> {
        let digest = digest(token?);
        self.browsers
            .iter()
            .position(|browser| browser.digest == digest)
    }
}

/// The state file, held by this process until it exits.
struct StateFile {
    path: PathBuf,
    /// Dropping this releases the lock. The state file itself cannot carry it,
    /// because every save replaces that file.
    _lock: File,
}

impl StateFile {
    /// Fails when another process holds `path`.
    fn own(path: PathBuf) -> std::io::Result<Self> {
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let lock = options.open(with_suffix(&path, ".lock"))?;
        let contended = fs2::lock_contended_error().raw_os_error();
        let deadline = Instant::now() + OWNER_EXIT_WAIT;
        while let Err(error) = fs2::FileExt::try_lock_exclusive(&lock) {
            if error.raw_os_error() != contended || Instant::now() >= deadline {
                return Err(error);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(Self { path, _lock: lock })
    }
}

pub(super) struct SignIn {
    state: Mutex<Stored>,
    file: Option<StateFile>,
    clock: Clock,
}

impl SignIn {
    /// State for this process only, with `session_token` already signed in.
    pub(super) fn in_memory(session_token: &str) -> Self {
        Self {
            state: Mutex::new(Stored {
                sessions: BTreeMap::from([(digest(session_token), u64::MAX)]),
                ..Stored::default()
            }),
            file: None,
            clock: Box::new(unix_now),
        }
    }

    /// State kept in `file`. `login_token` is derived from the configured
    /// username and password, so changing either signs every browser out.
    ///
    /// While another proxy owns `file`, this one leaves it alone and starts
    /// with nobody signed in: it could not see a session the owner ends.
    pub(super) fn open(file: PathBuf, login_token: &str, clock: Clock) -> Self {
        let file = match StateFile::own(file) {
            Ok(file) => file,
            Err(error) => {
                tracing::warn!(%error, "sign-in state is unavailable, probably in use by another proxy; sign-ins here last until this proxy stops");
                return Self {
                    state: Mutex::default(),
                    file: None,
                    clock,
                };
            }
        };
        let login = digest(login_token);
        let mut state = Stored::default();
        if !file.path.exists() {
            // Earlier releases gave every browser `login_token` itself. Keep
            // it as one shared session for as long as those cookies can last.
            let expires = clock() + SESSION_MAX_AGE_SECONDS;
            state.sessions.insert(login.clone(), expires);
        } else {
            match read_state(&file.path) {
                Ok(stored) if stored.login == login => state = stored,
                Ok(_) => tracing::info!("operator login changed; every browser must sign in again"),
                Err(error) => {
                    tracing::warn!(%error, "sign-in state unreadable; every browser must sign in again");
                    // The count is unknown, so the next failure pauses.
                    state.attempts.failures = PAUSE_AFTER - 1;
                    state.attempts.last_failure = clock();
                }
            }
        }
        state.login = login;
        let sign_in = Self {
            state: Mutex::new(state),
            file: Some(file),
            clock,
        };
        sign_in.save(&sign_in.lock());
        sign_in
    }

    /// Check one password, unless sign-in is paused. The check and the count
    /// happen under one lock, so parallel attempts cannot outrun the pause.
    /// Only `start_session` clears the count: a script that sends the password
    /// with every request does not.
    pub(super) fn attempt(
        &self,
        browser: Option<&str>,
        password_matches: impl FnOnce() -> bool,
    ) -> Attempt {
        let now = (self.clock)();
        let mut state = self.lock();
        let attempts = match state.known_browser(browser) {
            Some(index) => &mut state.browsers[index].attempts,
            None => &mut state.attempts,
        };
        if let Some(seconds) = attempts.paused_for(now) {
            return Attempt::Paused { seconds };
        }
        if password_matches() {
            return Attempt::Accepted;
        }
        attempts.fail(now);
        let pause_seconds = attempts.pause_seconds();
        self.save(&state);
        if pause_seconds > 0 {
            tracing::warn!(
                pause_seconds,
                "sign-in paused after repeated failed attempts"
            );
        }
        Attempt::Wrong
    }

    /// Sign a browser in after an accepted attempt. Returns its new session
    /// token and the token that lets it be recognised at its next sign-in.
    pub(super) fn start_session(&self, browser: Option<&str>) -> (String, String) {
        let session = random_token();
        let now = (self.clock)();
        let mut state = self.lock();
        let browser = match (browser, state.known_browser(browser)) {
            (Some(token), Some(index)) => {
                state.browsers.remove(index);
                token.to_owned()
            }
            _ => {
                state.attempts = Attempts::default();
                random_token()
            }
        };
        state.browsers.push(KnownBrowser {
            digest: digest(&browser),
            attempts: Attempts::default(),
        });
        if state.browsers.len() > MAX_KNOWN_BROWSERS {
            state.browsers.remove(0);
        }
        state.sessions.retain(|_, expires| *expires > now);
        state
            .sessions
            .insert(digest(&session), now + SESSION_MAX_AGE_SECONDS);
        self.save(&state);
        (session, browser)
    }

    pub(super) fn has_session(&self, token: &str) -> bool {
        let now = (self.clock)();
        self.lock()
            .sessions
            .get(&digest(token))
            .is_some_and(|expires| *expires > now)
    }

    pub(super) fn end_session(&self, token: &str) {
        let mut state = self.lock();
        if state.sessions.remove(&digest(token)).is_some() {
            self.save(&state);
        }
    }

    fn lock(&self) -> MutexGuard<'_, Stored> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn save(&self, state: &Stored) {
        let Some(file) = &self.file else { return };
        if let Err(error) = write_state(&file.path, state) {
            tracing::warn!(%error, "sign-in state not saved; a restart will lose this change");
        }
    }
}

fn digest(token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}

fn random_token() -> String {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).expect("OS randomness required for sign-in tokens");
    URL_SAFE_NO_PAD.encode(bytes)
}

fn read_state(file: &Path) -> anyhow::Result<Stored> {
    let text = read_mode_0600_secret(file, "sign-in state")?;
    Ok(serde_json::from_str(&text)?)
}

/// Replace `file` whole, so a crash leaves either the old state or the new.
fn write_state(file: &Path, state: &Stored) -> anyhow::Result<()> {
    let next = with_suffix(file, ".next");
    let _ = std::fs::remove_file(&next);
    let mut out = create_session_secret_file(&next)?;
    out.write_all(&serde_json::to_vec(state)?)?;
    out.sync_all()?;
    drop(out);
    std::fs::rename(&next, file)?;
    Ok(())
}

/// The sign-in state file that belongs to a session secret.
pub(super) fn state_path(session_secret: &Path) -> PathBuf {
    with_suffix(session_secret, ".sign-in.json")
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}
