//! The daemon's side of the delete guard: the guard folder, the environment
//! of each bash call, reading back refusals, and the self-test.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ocean_spawn::Purpose;
use tokio::process::Command;
use tokio::time::timeout;

use super::program::{
    self, account_home, find_real, message, open_record, RecordLine, RecordResult, Settings,
    CLAIMS, GUARDS, MARKER, RECORD, SETTINGS, TEST_FOLDER,
};
use super::rules::{Program, Protected};
use super::{GuardConfig, GuardState, GuardStatus, OFF_SWITCH};
use crate::output_meta::OutputMeta;
use crate::progress::ToolProgress;
use crate::tools::bash::{shell_command, BashTool};
use crate::types::AgentToolResult;

const BASH_ENV_FILE: &str = "bash-env";
const LOCK_FILE: &str = "lock";
/// A link beside the guard folders to the one in use.
const FIXED_NAME: &str = "bin";
/// The longest a bash call waits for the self-test.
const WAIT_LIMIT: Duration = Duration::from_secs(30);
/// The longest a self-test may take. macOS scans a program file before its
/// first run, which can take a while on a busy machine.
const SELF_TEST_LIMIT: Duration = Duration::from_secs(120);
const CLAIMS_KEPT_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// Refusals shown at the top of one bash result.
const MAX_SHOWN: usize = 10;
/// What bash searches when it is started without a `PATH`.
const DEFAULT_PATH: &str = "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

enum Phase {
    Starting,
    Active,
    Off,
    Broken { failure: Failure, since: Instant },
}

#[derive(Debug, Clone)]
struct Failure {
    /// Shown in `/health`, so it contains no path.
    reason: String,
    /// Whether new files could help.
    rebuild: bool,
}

impl Failure {
    fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            rebuild: true,
        }
    }
}

/// The delete guard of one daemon.
pub struct DeleteGuard {
    config: GuardConfig,
    settings: Settings,
    problems: Vec<String>,
    phase: Mutex<Phase>,
    /// Held while the folder is checked, built or tested.
    folder: tokio::sync::Mutex<Option<GuardFolder>>,
    record: Mutex<Record>,
}

impl std::fmt::Debug for DeleteGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeleteGuard")
            .field("status", &self.status())
            .finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

impl DeleteGuard {
    /// Build the guard folder. The bash tool waits for the self-test, which
    /// [`start`](Self::start) runs ahead of the first command.
    pub fn new(mut config: GuardConfig) -> Arc<Self> {
        config.bash_env = config.bash_env.filter(|own| !is_guard_file(own));
        let home = config.home.clone().or_else(account_home);
        let mut problems = config.problems.clone();
        let mut expand = |name: &str, entries: &[String]| -> Vec<PathBuf> {
            let mut paths = Vec::new();
            for entry in entries {
                match (entry.strip_prefix("~/"), &home) {
                    (Some(rest), Some(home)) => paths.push(home.join(rest)),
                    (None, _) if entry.starts_with('/') => paths.push(PathBuf::from(entry)),
                    _ => problems.push(format!("an entry in delete_guard.{name} was ignored")),
                }
            }
            paths
        };
        let mut protected = Protected::built_in(
            account_home().into_iter().chain(config.home.clone()),
            config.settings_folders.clone(),
        );
        protected
            .locked
            .extend([absolute(&config.config), absolute(&config.state)]);
        protected.locked.extend(expand("protect", &config.protect));
        protected.keep_children = expand("keep_children", &config.keep_children);
        let settings = Settings {
            revision: config.revision.clone(),
            protected,
        };
        let record = Record::new(config.state.join(RECORD));
        let mut guard = Self {
            settings,
            problems,
            phase: Mutex::new(if config.enabled {
                Phase::Starting
            } else {
                Phase::Off
            }),
            folder: tokio::sync::Mutex::new(None),
            record: Mutex::new(record),
            config,
        };
        if guard.config.enabled {
            let mut folder = None;
            match guard.build(&mut folder, true) {
                Ok(()) => {
                    if let Some(folder) = &folder {
                        clean_up(&guard.config.state.join(GUARDS), &folder.path);
                        lock(&guard.record).guard = folder.name();
                    }
                }
                Err(failure) => guard.set_broken(failure),
            }
            *guard.folder.get_mut() = folder;
        }
        Arc::new(guard)
    }

    /// Run the self-test in the background.
    pub fn start(self: &Arc<Self>) {
        if !self.config.enabled {
            return;
        }
        let guard = Arc::clone(self);
        tokio::spawn(async move {
            let _ = guard.ready().await;
        });
    }

    pub fn status(&self) -> GuardStatus {
        let (state, reason) = match &*lock(&self.phase) {
            Phase::Starting => (GuardState::Starting, None),
            Phase::Active => (GuardState::Active, None),
            Phase::Off => (
                GuardState::Off,
                Some(format!("turned off with {OFF_SWITCH}=off")),
            ),
            Phase::Broken { failure, .. } => (GuardState::Broken, Some(failure.reason.clone())),
        };
        let reasons: Vec<String> = reason
            .into_iter()
            .chain(
                self.problems
                    .iter()
                    .filter(|_| state != GuardState::Off)
                    .cloned(),
            )
            .collect();
        let mut record = lock(&self.record);
        // Also counts a refusal in a call that was cancelled, or in a program
        // that outlived its call.
        record.read_new();
        GuardStatus {
            state,
            reason: (!reasons.is_empty()).then(|| reasons.join("; ")),
            refusals_since_start: record.refusals,
            last_refusal_at: record.last_refusal.clone(),
        }
    }

    /// Start one bash call. `None` when the guard is off.
    pub(in crate::tools) async fn begin(
        self: &Arc<Self>,
        folder: Option<&Path>,
        session: Option<&str>,
        tool_call: &str,
    ) -> Result<Option<Launch>, String> {
        if matches!(*lock(&self.phase), Phase::Off) {
            return Ok(None);
        }
        // In a task of its own, so a call that stops waiting or is cancelled
        // does not stop the self-test.
        let guard = Arc::clone(self);
        let ready = tokio::spawn(async move { guard.ready().await });
        let guard_folder = match timeout(WAIT_LIMIT, ready).await {
            Ok(Ok(ready)) => ready.map_err(|failure| failure.reason),
            Ok(Err(_)) => Err("its self-test stopped unexpectedly".to_owned()),
            Err(_) => Err("its self-test has not finished".to_owned()),
        }
        .map_err(|reason| paused(&reason))?;
        let call = uuid::Uuid::new_v4().to_string();
        let open = OpenCall::default();
        lock(&self.record).open_calls.insert(call.clone(), open);
        let working_folder = match folder {
            Some(folder) => Some(absolute(folder)),
            None => std::env::current_dir().ok(),
        };
        let mut launch = Launch::new(self, &guard_folder, &call);
        launch.set(program::VAR_FOLDER, working_folder.map(Into::into));
        launch.set(program::VAR_SESSION, session.and_then(plain_value));
        launch.set(program::VAR_TOOL_CALL, plain_value(tool_call));
        Ok(Some(launch))
    }

    /// Make sure the guard works: its files are intact and its self-test has
    /// passed. Writes nothing when both already hold.
    async fn ready(&self) -> Result<PathBuf, Failure> {
        let mut folder = self.folder.lock().await;
        let last_failure = match &*lock(&self.phase) {
            Phase::Broken { failure, since } if since.elapsed() < self.config.retry_after => {
                return Err(failure.clone());
            }
            Phase::Broken { failure, .. } => Some(failure.clone()),
            _ => None,
        };
        let intact = folder.as_ref().is_some_and(|f| f.is_intact(self));
        if let (true, Phase::Active, Some(folder)) = (intact, &*lock(&self.phase), &*folder) {
            return Ok(folder.public.clone());
        }
        let fresh = last_failure.as_ref().is_some_and(|f| f.rebuild);
        if last_failure.is_none() && !intact {
            tracing::warn!("delete guard files were damaged; rebuilding them");
            *lock(&self.phase) = Phase::Starting;
        }
        let result: Result<PathBuf, Failure> = async {
            if fresh || !intact {
                self.build(&mut folder, fresh)?;
            }
            let folder = folder
                .as_ref()
                .ok_or_else(|| Failure::new("its folder is missing"))?;
            lock(&self.record).guard = folder.name();
            let path = folder.public.clone();
            self.self_test(&path).await?;
            Ok(path)
        }
        .await;
        match &result {
            Ok(_) => {
                tracing::info!("delete guard active");
                *lock(&self.phase) = Phase::Active;
            }
            Err(failure) => self.set_broken(failure.clone()),
        }
        result
    }

    fn set_broken(&self, failure: Failure) {
        let reason = &failure.reason;
        tracing::error!(%reason, "delete guard is not working; the bash tool refuses commands");
        *lock(&self.phase) = Phase::Broken {
            failure,
            since: Instant::now(),
        };
    }

    fn build(&self, folder: &mut Option<GuardFolder>, fresh: bool) -> Result<(), Failure> {
        GuardFolder::build(self, folder, fresh)
            .map_err(|error| Failure::new(format!("its files could not be created ({error})")))?;
        // A guard that `sudo` runs as root adds to the record, but does not
        // create it.
        if let Err(error) = open_record(&self.config.state, true) {
            tracing::warn!(%error, "delete guard record could not be created");
        }
        Ok(())
    }

    /// Use the guard the way a command would. Nothing here writes a file, so
    /// it also works on a full disk or a read-only state folder.
    async fn self_test(&self, folder: &Path) -> Result<(), Failure> {
        let protected = quote(folder.join(TEST_FOLDER).as_os_str());
        let missing = quote(folder.join("no-such-file").as_os_str());
        // Once through the shell function and once through the search path.
        let mut script = OsString::from("t() { if \"$@\"; then printf 0; else printf 1; fi; }; ");
        script.push("printf 'ocean-guard-self-test:'; ");
        for (command, path) in [
            ("t rm -rf ", &protected),
            ("t command rm -rf ", &protected),
            ("t rm -f ", &missing),
            ("t command rm -f ", &missing),
        ] {
            script.push(command);
            script.push(path);
            script.push("; ");
        }
        let mut command = shell_command(&script, Purpose::Probe);
        let launch = Launch::for_self_test(self, folder);
        launch.apply(&mut command);
        command.env(program::VAR_SELF_TEST, "1");
        let limit = SELF_TEST_LIMIT.as_millis() as u64;
        let output = BashTool::for_cwd(folder.to_path_buf())
            .run_captured(command, None, None, limit, limit, ToolProgress::default())
            .await
            .map_err(|error| {
                // The lines after the first are its output, which has paths.
                let error = error.lines().next().unwrap_or_default();
                Failure {
                    reason: format!("its self-test did not finish ({error})"),
                    rebuild: false,
                }
            })?;
        let output = text_of(&output);
        if !output.contains("self-test:1100") {
            tracing::error!(%output, "delete guard self-test failed");
        }
        if !folder.join(TEST_FOLDER).is_dir() || !output.contains("self-test:11") {
            return Err(Failure::new(
                "its self-test could delete a protected folder",
            ));
        }
        if !output.contains("self-test:1100") {
            return Err(Failure::new(
                "its self-test could not run an allowed command",
            ));
        }
        Ok(())
    }
}

/// The bash tool's answer while the guard does not work.
fn paused(reason: &str) -> String {
    format!(
        "ocean: bash is paused because the delete guard is not working: {reason}. Other tools \
         still work. Tell the owner to fix this, or to restart the daemon with {OFF_SWITCH}=off."
    )
}

/// A value that can go in an environment variable.
fn plain_value(value: &str) -> Option<OsString> {
    let value: String = value
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    (!value.is_empty()).then(|| value.into())
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

fn text_of(result: &AgentToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|part| part.as_text())
        .collect::<Vec<_>>()
        .join("\n")
}

// --- One bash call -------------------------------------------------------

/// The environment of one bash call. Dropping it forgets the call.
pub(in crate::tools) struct Launch {
    guard: Option<Arc<DeleteGuard>>,
    guard_folder: PathBuf,
    call: String,
    variables: Vec<(&'static str, Option<OsString>)>,
}

impl Launch {
    fn new(guard: &Arc<DeleteGuard>, guard_folder: &Path, call: &str) -> Self {
        let mut launch = Self::for_self_test(guard, guard_folder);
        launch.guard = Some(Arc::clone(guard));
        launch.call = call.to_owned();
        launch.set(program::VAR_CALL, Some(call.into()));
        launch.set(program::VAR_STARTED, Some(started_now().into()));
        launch
    }

    /// The same environment without a call to count anything against.
    fn for_self_test(guard: &DeleteGuard, guard_folder: &Path) -> Self {
        let mut launch = Self {
            guard: None,
            guard_folder: guard_folder.to_path_buf(),
            call: String::new(),
            variables: Vec::new(),
        };
        launch.set(
            "BASH_ENV",
            Some(guard_folder.join(BASH_ENV_FILE).into_os_string()),
        );
        launch.set(program::VAR_HOME, guard.config.home.clone().map(Into::into));
        launch.set(
            program::VAR_CONFIG,
            Some(absolute(&guard.config.config).into()),
        );
        for name in [
            program::VAR_CALL,
            program::VAR_STARTED,
            program::VAR_FOLDER,
            program::VAR_SESSION,
            program::VAR_TOOL_CALL,
            program::VAR_SELF_TEST,
            program::VAR_BEHIND,
            program::VAR_DESTINATION,
        ] {
            launch.set(name, None);
        }
        launch
    }

    /// `None` removes a variable that the daemon itself was started with.
    fn set(&mut self, name: &'static str, value: Option<OsString>) {
        self.variables.retain(|(other, _)| *other != name);
        self.variables.push((name, value));
    }

    pub(in crate::tools) fn apply(&self, command: &mut Command) {
        for (name, value) in &self.variables {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        let path = std::env::var_os("PATH").unwrap_or_else(|| DEFAULT_PATH.into());
        command.env("PATH", self.with_guard_first(path.as_bytes()));
    }

    /// The call's command now runs, in a process group of its own.
    pub(in crate::tools) fn started(&self, group: Option<u32>) {
        let Some(guard) = &self.guard else { return };
        if let Some(call) = lock(&guard.record).open_calls.get_mut(&self.call) {
            call.group = group.and_then(|id| id.try_into().ok());
        }
    }

    /// `path` with the guard folder in front.
    pub(in crate::tools) fn search_path(&self, path: &str) -> String {
        self.with_guard_first(path.as_bytes())
            .to_string_lossy()
            .into_owned()
    }

    fn with_guard_first(&self, path: &[u8]) -> OsString {
        let guard = self.guard_folder.as_os_str().as_bytes();
        let mut joined = guard.to_vec();
        for folder in path.split(|byte| *byte == b':') {
            if folder != guard {
                joined.push(b':');
                joined.extend_from_slice(folder);
            }
        }
        OsString::from_vec(joined)
    }

    /// Put the call's refusals at the top of its result and make it an error.
    /// Agents hide error output, and `;` carries on after a refusal.
    pub(in crate::tools) fn finish(
        self,
        result: Result<AgentToolResult, String>,
    ) -> Result<AgentToolResult, String> {
        let Some(guard) = &self.guard else {
            return result;
        };
        let refusals = {
            let mut record = lock(&guard.record);
            record.read_new();
            let call = record.open_calls.remove(&self.call);
            call.unwrap_or_default().refusals
        };
        if refusals.is_empty() {
            return result;
        }
        let mut lines: Vec<String> = refusals.iter().take(MAX_SHOWN).cloned().collect();
        if refusals.len() > MAX_SHOWN {
            lines.push(format!(
                "ocean: {} more refusals are not shown",
                refusals.len() - MAX_SHOWN
            ));
        }
        let output = result.map_or_else(
            |error| error,
            |result| {
                // An error result has no place for the note on how to read
                // the rest of a long output, so keep it in the text.
                let mut text = text_of(&result);
                if let Some(footer) = result.output.as_ref().and_then(OutputMeta::footer) {
                    text.push_str("\n\n");
                    text.push_str(&footer);
                }
                text
            },
        );
        Err(format!("{}\n\n{output}", lines.join("\n")))
    }
}

impl Drop for Launch {
    fn drop(&mut self) {
        if let Some(guard) = &self.guard {
            lock(&guard.record).open_calls.remove(&self.call);
        }
    }
}

/// The time to compare creation times with, in nanoseconds.
fn started_now() -> String {
    // Linux stamps files with a clock that only moves on every few
    // milliseconds, so a new file could look older than a precise time.
    #[cfg(target_os = "linux")]
    {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `time` is a valid place for the result.
        if unsafe { libc::clock_gettime(libc::CLOCK_REALTIME_COARSE, &mut time) } == 0 {
            return format!("{}{:09}", time.tv_sec, time.tv_nsec);
        }
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .to_string()
}

// --- The record ----------------------------------------------------------

/// A bash call that has not finished.
#[derive(Default)]
struct OpenCall {
    /// The process group of its command.
    group: Option<i32>,
    refusals: Vec<String>,
}

/// Reads back what the guard programs of this daemon wrote.
struct Record {
    path: PathBuf,
    /// The name of this daemon's guard folder.
    guard: String,
    offset: u64,
    open_calls: HashMap<String, OpenCall>,
    refusals: u64,
    last_refusal: Option<String>,
}

impl Record {
    fn new(path: PathBuf) -> Self {
        let offset = std::fs::metadata(&path).map_or(0, |meta| meta.len());
        Self {
            path,
            guard: String::new(),
            offset,
            open_calls: HashMap::new(),
            refusals: 0,
            last_refusal: None,
        }
    }

    fn read_new(&mut self) {
        let text = match self.new_text() {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return,
            Err(error) => {
                tracing::warn!(%error, "delete guard record could not be read");
                return;
            }
        };
        for line in text.split(|byte| *byte == b'\n') {
            let Ok(line) = serde_json::from_slice::<RecordLine>(line) else {
                continue;
            };
            if line.guard != self.guard || line.result != RecordResult::Refused {
                continue;
            }
            tracing::warn!(
                program = %line.program,
                protected = %line.protected,
                reason = %line.reason,
                session_id = line.session_id.as_deref().unwrap_or_default(),
                tool_call_id = line.tool_call_id.as_deref().unwrap_or_default(),
                "delete guard refused a command"
            );
            self.refusals += 1;
            self.last_refusal = Some(line.time);
            let call = match line.call_id {
                Some(id) => self.open_calls.get_mut(&id),
                // The command cleaned its environment, as `sudo` does.
                None => self
                    .open_calls
                    .values_mut()
                    .find(|call| call.group.is_some() && call.group == line.process_group),
            };
            if let Some(call) = call {
                call.refusals.push(message(&line.program, &line.reason));
            }
        }
    }

    /// The complete lines written since the last read.
    fn new_text(&mut self) -> io::Result<Vec<u8>> {
        let mut file = File::open(&self.path)?;
        let length = file.metadata()?.len();
        if length < self.offset {
            self.offset = 0; // Someone started the file again.
        }
        if length == self.offset {
            return Ok(Vec::new());
        }
        file.seek(SeekFrom::Start(self.offset))?;
        let mut text = Vec::new();
        file.read_to_end(&mut text)?;
        let complete = text
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |end| end + 1);
        text.truncate(complete);
        self.offset += complete as u64;
        Ok(text)
    }
}

// --- The guard folder ----------------------------------------------------

/// What identifies a guard program file. A changed one is replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Print {
    file: (u64, u64),
    size: u64,
    modified: (i64, i64),
}

impl Print {
    fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        (meta.is_file() && meta.mode() & 0o100 != 0).then(|| Self {
            file: (meta.dev(), meta.ino()),
            size: meta.size(),
            modified: (meta.mtime(), meta.mtime_nsec()),
        })
    }
}

struct GuardFolder {
    path: PathBuf,
    /// The path that commands get. It stays the same when the daemon restarts,
    /// because build tools save the paths of the programs they find.
    public: PathBuf,
    /// Held while this daemon runs, so another one does not clean up.
    lock: File,
    programs: Vec<(Program, Print)>,
}

impl GuardFolder {
    fn is_intact(&self, guard: &DeleteGuard) -> bool {
        let same_lock = match (
            std::fs::metadata(self.path.join(LOCK_FILE)),
            self.lock.metadata(),
        ) {
            (Ok(file), Ok(held)) => (file.dev(), file.ino()) == (held.dev(), held.ino()),
            _ => false,
        };
        same_lock
            && same_file(&self.public, &self.path)
            && self.path.join(TEST_FOLDER).is_dir()
            && self
                .programs
                .iter()
                .all(|(program, print)| self.print(*program).as_ref() == Some(print))
            && text_files(guard, &self.public)
                .iter()
                .all(|(name, text)| std::fs::read(self.path.join(name)).is_ok_and(|t| t == *text))
    }

    fn name(&self) -> String {
        let name = self.path.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }

    fn print(&self, program: Program) -> Option<Print> {
        Print::of(&self.path.join(program.name()))
    }

    /// Create or repair the folder. `fresh` replaces files that look intact.
    /// Every file is put in place with a rename, so running commands never
    /// see a missing or partial one.
    fn build(guard: &DeleteGuard, slot: &mut Option<Self>, fresh: bool) -> io::Result<()> {
        if !guard.config.state.is_absolute() {
            return Err(io::Error::new(ErrorKind::NotFound, "no state folder"));
        }
        let guards = guard.config.state.join(GUARDS);
        private_folder(&guards)?;
        if slot.is_none() {
            *slot = Some(Self::claim_name(&guards, &guard.config.revision)?);
        }
        let Some(folder) = slot else {
            return Err(ErrorKind::NotFound.into());
        };
        private_folder(&folder.path.join(TEST_FOLDER))?;
        let lock_path = folder.path.join(LOCK_FILE);
        if !lock_path.exists() {
            folder.lock = take_lock(&lock_path)?.ok_or(ErrorKind::WouldBlock)?;
        }
        folder.write_texts(guard, fresh)?;
        folder.build_programs(&guard.config.program, fresh)?;
        // Only now, because a script of an earlier daemon may be using it.
        folder.public = fixed_path(&guards, &folder.path);
        folder.write_texts(guard, false)
    }

    fn write_texts(&self, guard: &DeleteGuard, fresh: bool) -> io::Result<()> {
        for (name, text) in text_files(guard, &self.public) {
            let path = self.path.join(name);
            if fresh || !std::fs::read(&path).is_ok_and(|current| current == text) {
                replace(&path, |new| write_private(new, &text))?;
            }
        }
        Ok(())
    }

    /// A folder name no running daemon uses.
    fn claim_name(guards: &Path, revision: &str) -> io::Result<Self> {
        let revision: String = revision
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
            .take(40)
            .collect();
        let name = format!("{revision}-{}", std::process::id());
        // A container can have the same process id as another daemon.
        for attempt in 1..10 {
            let path = guards.join(match attempt {
                1 => name.clone(),
                _ => format!("{name}-{attempt}"),
            });
            private_folder(&path)?;
            if let Some(lock) = take_lock(&path.join(LOCK_FILE))? {
                return Ok(Self {
                    public: path.clone(),
                    path,
                    lock,
                    programs: Vec::new(),
                });
            }
        }
        Err(ErrorKind::WouldBlock.into())
    }

    fn build_programs(&mut self, daemon: &Path, fresh: bool) -> io::Result<()> {
        let intact = |program: Program| {
            let known = self.programs.iter().find(|(other, _)| *other == program);
            known.is_some_and(|(_, print)| self.print(program).as_ref() == Some(print))
        };
        let mut sources: Vec<PathBuf> = Program::ALL
            .into_iter()
            .filter(|program| intact(*program))
            .map(|program| self.path.join(program.name()))
            .collect();
        let originals = [std::fs::canonicalize(daemon).unwrap_or_else(|_| daemon.to_path_buf())]
            .into_iter()
            // An update can remove the file while the daemon still runs it.
            .chain(cfg!(target_os = "linux").then(|| PathBuf::from("/proc/self/exe")));
        if fresh {
            sources.splice(0..0, originals);
        } else {
            sources.extend(originals);
        }
        let has_rsync = [std::env::var_os("PATH"), Some(EXTRA_PATH.into())]
            .into_iter()
            .any(|path| find_real(OsStr::new("rsync"), path, |_| false).is_some());
        let first = self.path.join(Program::ALL[0].name());
        let mut programs = Vec::new();
        for program in Program::ALL {
            let path = self.path.join(program.name());
            if program == Program::Rsync && !has_rsync {
                continue;
            }
            if fresh || !intact(program) {
                if path == first {
                    replace(&path, |new| {
                        let mut result = Err(ErrorKind::NotFound.into());
                        for source in sources.iter().filter(|source| **source != path) {
                            result = link_program(source, new);
                            if result.is_ok() {
                                break;
                            }
                        }
                        result
                    })?;
                } else {
                    replace(&path, |new| {
                        std::fs::hard_link(&first, new)
                            .or_else(|_| std::os::unix::fs::symlink(Program::ALL[0].name(), new))
                    })?;
                }
            }
            let print = Print::of(&path).ok_or(ErrorKind::PermissionDenied)?;
            programs.push((program, print));
        }
        self.programs = programs;
        Ok(())
    }
}

/// Where rsync is often installed but a service's `PATH` does not look.
const EXTRA_PATH: &str = "/opt/homebrew/bin:/usr/local/bin";

/// Make `new` the daemon's program without using more disk where possible.
fn link_program(source: &Path, new: &Path) -> io::Result<()> {
    // On macOS a second name for a running program's file changes the path
    // that the system reports for the process, and the updaters check the
    // daemon's path. It can also kill a program that is starting while a name
    // of its file is added or removed. So the guard gets its own copy there,
    // which shares its blocks with the original.
    let is_running = cfg!(target_os = "macos")
        && std::env::current_exe().map_or(true, |own| same_file(&own, source));
    if !is_running && std::fs::hard_link(source, new).is_ok() {
        return Ok(());
    }
    let _ = std::fs::remove_file(new);
    std::fs::copy(source, new)?;
    std::fs::set_permissions(new, std::fs::Permissions::from_mode(0o700))
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

/// Create a file next to `path` with `make`, then move it into place.
fn replace(path: &Path, make: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    let mut name = OsString::from(".new-");
    name.push(path.file_name().unwrap_or_default());
    let new = path.with_file_name(name);
    let _ = std::fs::remove_file(&new);
    make(&new)
        .and_then(|()| std::fs::rename(&new, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&new);
        })
}

fn private_folder(path: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

fn write_private(path: &Path, text: &[u8]) -> io::Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(text)
}

/// Lock a folder's lock file for as long as the returned file is open.
/// `None` when another daemon holds it.
fn take_lock(path: &Path) -> io::Result<Option<File>> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    // SAFETY: `file` is open for the whole call.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(file));
    }
    match io::Error::last_os_error() {
        error if error.kind() == ErrorKind::WouldBlock => Ok(None),
        error => Err(error),
    }
}

/// Let the fixed name lead to this daemon's folder `own`, and return the path
/// to use. Another running daemon with the same state folder keeps the name.
fn fixed_path(guards: &Path, own: &Path) -> PathBuf {
    let fixed = guards.join(FIXED_NAME);
    if same_file(&fixed, own) {
        return fixed;
    }
    if let Ok(None) = take_lock(&fixed.join(LOCK_FILE)) {
        return own.to_path_buf();
    }
    let name = own.file_name().unwrap_or_default();
    match replace(&fixed, |new| std::os::unix::fs::symlink(name, new)) {
        Ok(()) => fixed,
        Err(error) => {
            tracing::warn!(%error, "delete guard folder has no fixed name");
            own.to_path_buf()
        }
    }
}

/// Keep this daemon's folder and the most recent other one, which a command
/// of the previous daemon may still use. Remove older ones and old claims.
fn clean_up(guards: &Path, own: &Path) {
    let Ok(entries) = std::fs::read_dir(guards) else {
        return;
    };
    let mut others: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .filter(|path| path != own)
        .filter_map(|path| {
            let made = std::fs::symlink_metadata(path.join(MARKER)).ok()?;
            Some((made.modified().ok()?, path))
        })
        .collect();
    others.sort_by_key(|(made, _)| std::cmp::Reverse(*made));
    for (_, path) in others.into_iter().skip(1) {
        // Hold the lock while removing, so a daemon cannot take the name.
        if let Ok(Some(_lock)) = take_lock(&path.join(LOCK_FILE)) {
            if let Err(error) = std::fs::remove_dir_all(&path) {
                tracing::warn!(%error, "an old delete guard folder could not be removed");
            }
        }
    }
    let claims = std::fs::read_dir(guards.join(CLAIMS));
    for claim in claims.into_iter().flatten().flatten() {
        let old = claim
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|made| made.elapsed().is_ok_and(|age| age > CLAIMS_KEPT_FOR));
        if old {
            let _ = std::fs::remove_file(claim.path());
        }
    }
}

fn text_files(guard: &DeleteGuard, folder: &Path) -> [(&'static str, Vec<u8>); 3] {
    [
        (
            MARKER,
            b"Guard programs of a running Ocean daemon.\n".to_vec(),
        ),
        (
            SETTINGS,
            serde_json::to_vec_pretty(&guard.settings).unwrap_or_default(),
        ),
        (
            BASH_ENV_FILE,
            bash_env(folder, guard.config.bash_env.as_deref()),
        ),
    ]
}

/// The file bash reads after the login files, which can reorder `PATH`.
fn bash_env(folder: &Path, users_own: Option<&OsStr>) -> Vec<u8> {
    let mut text = Vec::new();
    let mut line = |parts: &[&[u8]]| {
        for part in parts {
            text.extend_from_slice(part);
        }
        text.push(b'\n');
    };
    let guard = quote(folder.as_os_str());
    line(&[b"# Ocean delete guard. Bash loads this through BASH_ENV."]);
    // `bash -x` traces to the error stream, so the groups keep this file out
    // of a script's trace.
    line(&[b"{"]);
    line(&[b"if [ -n \"${__ocean_guard_loading-}\" ]; then return 0; fi"]);
    line(&[b"__ocean_guard_loading=1"]);
    if let Some(own) = users_own {
        // In double quotes, because bash expands variables in BASH_ENV.
        let own = own.to_string_lossy().replace('"', "\\\"");
        line(&[b"__ocean_guard_own=\"", own.as_bytes(), b"\""]);
        line(&[b"[ -r \"$__ocean_guard_own\" ] || __ocean_guard_own=/dev/null"]);
        line(&[b"} 2>/dev/null"]);
        line(&[b". \"$__ocean_guard_own\""]);
        line(&[b"{"]);
    }
    line(&[b"__ocean_guard_folder=", guard.as_bytes()]);
    line(&[br#"case "${PATH-}" in
  "$__ocean_guard_folder" | "$__ocean_guard_folder":*) ;;
  *)
    __ocean_guard_path=":${PATH-}:"
    while :; do
      case "$__ocean_guard_path" in
        *":$__ocean_guard_folder:"*) ;;
        *) break ;;
      esac
      __ocean_guard_path="${__ocean_guard_path%%":$__ocean_guard_folder:"*}:${__ocean_guard_path#*":$__ocean_guard_folder:"}"
    done
    __ocean_guard_path="${__ocean_guard_path#:}"
    export PATH="$__ocean_guard_folder:${__ocean_guard_path%:}"
    ;;
esac"#]);
    // The search path alone covers the other two. Scripts test
    // `[ -x "$(command -v rsync)" ]`, and they stop a long `find &` with
    // `kill $!`, which would only stop the shell that runs a function.
    for program in [Program::Rm, Program::Unlink, Program::Mv] {
        let path = quote(folder.join(program.name()).as_os_str());
        let name = program.name().as_bytes();
        // A function that the user or a script exported stays, except in the
        // self-test, which is about the guard's own.
        line(&[
            b"if [ -n \"${",
            program::VAR_SELF_TEST.as_bytes(),
            b"-}\" ] || ! declare -F ",
            name,
            b" >/dev/null; then",
        ]);
        // With `return`, a failure under `set -e` ends the script in the
        // caller, where its ERR trap runs. The status is named because some
        // versions of bash return an older one inside a trap.
        line(&[
            b"function ",
            name,
            b" { ",
            path.as_bytes(),
            b" \"$@\" || return $?; }",
        ]);
        line(&[b"fi"]);
    }
    line(&[
        b"unset -v __ocean_guard_loading __ocean_guard_own __ocean_guard_folder __ocean_guard_path",
    ]);
    line(&[b"} 2>/dev/null"]);
    text
}

/// Whether `BASH_ENV` already names an Ocean guard's file, as it does when
/// the daemon itself was started from an Ocean shell.
fn is_guard_file(path: &OsStr) -> bool {
    Path::new(path)
        .parent()
        .is_some_and(|folder| folder.join(MARKER).exists())
}

/// `text` in single quotes for bash.
fn quote(text: &OsStr) -> OsString {
    let mut quoted = vec![b'\''];
    for byte in text.as_bytes() {
        match byte {
            b'\'' => quoted.extend_from_slice(b"'\\''"),
            byte => quoted.push(*byte),
        }
    }
    quoted.push(b'\'');
    OsString::from_vec(quoted)
}
