//! The guard program: what the daemon's own executable does when it is
//! started as `rm`, `unlink`, `mv`, `find` or `rsync` from a guard folder.
//!
//! It checks the arguments with [`rules::decide`](super::rules::decide), then
//! either refuses or replaces itself with the real program. It is started by
//! a shell, so everything it knows comes from its own folder and from the
//! `OCEAN_GUARD_*` variables of the bash call.

use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::rules::{
    decide, one_file_refusal, rsync_destination, Call, Decision, Program, Protected, Refusal,
};

/// Names inside a guard folder.
pub(super) const MARKER: &str = "ocean-delete-guard";
pub(super) const SETTINGS: &str = "settings.json";
pub(super) const TEST_FOLDER: &str = "self-test";
/// Names inside `<state>/ocean`.
pub(super) const GUARDS: &str = "delete-guard";
pub(super) const RECORD: &str = "delete-guard.jsonl";
pub(super) const CLAIMS: &str = "one";

pub(super) const VAR_CALL: &str = "OCEAN_GUARD_CALL";
pub(super) const VAR_STARTED: &str = "OCEAN_GUARD_STARTED";
pub(super) const VAR_FOLDER: &str = "OCEAN_GUARD_FOLDER";
pub(super) const VAR_SESSION: &str = "OCEAN_GUARD_SESSION";
pub(super) const VAR_TOOL_CALL: &str = "OCEAN_GUARD_TOOL_CALL";
/// Only for a guard whose settings file cannot be read.
pub(super) const VAR_HOME: &str = "OCEAN_GUARD_HOME";
pub(super) const VAR_CONFIG: &str = "OCEAN_GUARD_CONFIG";
pub(super) const VAR_SELF_TEST: &str = "OCEAN_GUARD_SELF_TEST";
/// The programs that this command has already gone through, by name and file.
pub(super) const VAR_BEHIND: &str = "OCEAN_GUARD_BEHIND";
/// The local destination of an rsync command that the guard let through.
pub(super) const VAR_DESTINATION: &str = "OCEAN_GUARD_DESTINATION";

/// Most paths kept in one record line.
const MAX_PATHS: usize = 20;

/// The settings file of a guard folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Settings {
    pub revision: String,
    pub protected: Protected,
}

/// One line of the record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct RecordLine {
    pub time: String,
    pub result: RecordResult,
    pub program: String,
    pub paths: Vec<String>,
    pub protected: String,
    pub reason: String,
    pub working_folder: Option<String>,
    pub session_id: Option<String>,
    pub tool_call_id: Option<String>,
    pub call_id: Option<String>,
    /// Finds the call of a command that cleaned its environment.
    pub process_group: Option<i32>,
    pub revision: String,
    /// The guard folder's name, which tells two running daemons apart.
    pub guard: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RecordResult {
    Refused,
    AllowedOne,
}

/// The line the agent sees for a refusal.
pub(super) fn message(program: &str, reason: &str) -> String {
    let done = if program == "mv" { "moved" } else { "deleted" };
    format!(
        "ocean: refused: {reason}. This {program} {done} nothing. Leave it in place and tell \
         the owner. If it must go, the owner can run the command in their own terminal."
    )
}

/// The home folder in the system's user record, whatever `HOME` says.
pub(super) fn account_home() -> Option<PathBuf> {
    let mut buffer = vec![0u8; 16 * 1024];
    // SAFETY: `record` is plain data that `getpwuid_r` fills in.
    let mut record: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found = std::ptr::null_mut();
    // SAFETY: every pointer is valid for the call, and the buffer's real
    // length is passed. `record` points into `buffer`, which outlives it.
    let status = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut record,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut found,
        )
    };
    if status != 0 || found.is_null() || record.pw_dir.is_null() {
        return None;
    }
    // SAFETY: on success `pw_dir` is a NUL-terminated string inside `buffer`.
    let home = unsafe { std::ffi::CStr::from_ptr(record.pw_dir) };
    let home = PathBuf::from(OsStr::from_bytes(home.to_bytes()));
    home.is_absolute().then_some(home)
}

/// Act as the guard if this process was started under a guarded name or from
/// a guard folder, and return otherwise. This never returns as a guard, even
/// when something is wrong: a daemon must not start because a shell wanted
/// `rm`.
pub fn run_if_guard() {
    let first = std::env::args_os().next();
    if let Some(program) = first.as_deref().and_then(program_at) {
        std::process::exit(run(program));
    }
    // `exec -a name rm`, `exec -l rm` and a link to it pass another name.
    let own = own_program();
    let Some(folder) = own.parent().filter(|folder| folder.join(MARKER).exists()) else {
        return;
    };
    // Where the programs are links to the first one, its name says nothing.
    let linked = std::fs::symlink_metadata(folder.join(Program::Unlink.name()))
        .is_ok_and(|meta| meta.is_symlink());
    if let (Some(program), false) = (program_at(own.as_os_str()), linked) {
        std::process::exit(run(program));
    }
    say("ocean: a delete guard program was started under another name, so it did nothing");
    std::process::exit(126);
}

/// The file of this process. macOS names it as it was started, and that can be
/// a link outside the guard folder.
fn own_program() -> PathBuf {
    let own = std::env::current_exe().unwrap_or_default();
    std::fs::canonicalize(&own).unwrap_or(own)
}

/// The guard program that a path names.
fn program_at(path: &OsStr) -> Option<Program> {
    Program::from_name(Path::new(path).file_name()?)
}

fn run(program: Program) -> i32 {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if program == Program::Rsync && is_checked_server(&args) {
        return run_real(program, &args);
    }
    let guard = Guard::from_process();
    let folder = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let refusal = match decide(
        &guard.settings.protected,
        guard.call.as_ref(),
        program,
        &args,
        &folder,
    ) {
        Decision::Pass => return run_real(program, &args),
        Decision::AllowOne(path) => match guard.use_the_one(program, &path) {
            Ok(()) => return run_real(program, &args),
            Err(refusal) => refusal,
        },
        Decision::Refuse(refusal) => refusal,
    };
    // The refusal stands even if it cannot be recorded or shown.
    let recorded = if guard.is_self_test(&refusal) {
        Ok(())
    } else {
        guard.record(RecordResult::Refused, program, &refusal)
    };
    say(&message(program.name(), &refusal.reason));
    if let Err(error) = recorded {
        say(&format!(
            "ocean: the refusal could not be recorded: {error}"
        ));
    }
    1
}

/// Whether this is the second half of an rsync command that was checked. On
/// macOS rsync starts itself again to write to a local destination. That
/// command does not name the sources, so it does not say where it deletes.
fn is_checked_server(args: &[OsString]) -> bool {
    let checked = std::env::var_os(VAR_DESTINATION);
    checked.is_some()
        && args.first().is_some_and(|arg| arg == "--server")
        && args.last() == checked.as_ref()
}

/// Print a line for the agent. A closed error stream is not a reason to crash.
fn say(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

struct Guard {
    /// The guard folder this program sits in.
    folder: Option<PathBuf>,
    settings: Settings,
    call: Option<Call>,
    /// The user this program runs as.
    user: u32,
}

impl Guard {
    fn from_process() -> Self {
        let folder = own_program()
            .parent()
            .filter(|folder| folder.join(MARKER).exists())
            .map(Path::to_path_buf);
        let settings = folder
            .as_deref()
            .and_then(|folder| std::fs::read(folder.join(SETTINGS)).ok())
            .and_then(|text| serde_json::from_slice(&text).ok())
            .unwrap_or_else(|| built_in_settings(folder.as_deref()));
        Self {
            folder,
            settings,
            call: call_from_env(),
            // SAFETY: this only reads the process's user id.
            user: unsafe { libc::geteuid() },
        }
    }

    /// `<state>/ocean`.
    fn state(&self) -> std::io::Result<&Path> {
        self.folder
            .as_deref()
            .and_then(state_of)
            .ok_or_else(|| std::io::Error::new(ErrorKind::NotFound, "no guard folder"))
    }

    fn is_self_test(&self, refusal: &Refusal) -> bool {
        let test_folder = self.folder.as_ref().map(|folder| folder.join(TEST_FOLDER));
        std::env::var_os(VAR_SELF_TEST).is_some()
            && test_folder
                .and_then(|folder| std::fs::canonicalize(folder).ok())
                .is_some_and(|folder| refusal.paths == [folder])
    }

    /// Spend the call's one file on `path`, or say why it cannot be.
    fn use_the_one(&self, program: Program, path: &Path) -> Result<(), Refusal> {
        let failed = |error: std::io::Error| {
            Refusal {
            reason: format!(
                "this {} needs the one-file allowance for {}, which could not be recorded ({error})",
                program.name(),
                path.display()
            ),
            ..one_file_refusal(program, path)
        }
        };
        if !self.claim(path).map_err(failed)? {
            return Err(one_file_refusal(program, path));
        }
        let allowed = Refusal {
            reason: "the one file allowed for this command".to_owned(),
            ..one_file_refusal(program, path)
        };
        self.record(RecordResult::AllowedOne, program, &allowed)
            .map_err(failed)
    }

    /// `sudo` runs the guard as root in a guard folder of the daemon's user.
    /// Then it creates nothing, because that user could not write to it later.
    fn may_create(&self) -> bool {
        let owner = |folder| std::fs::metadata(folder).ok().map(|meta| meta.uid());
        self.user != 0 || self.folder.as_deref().and_then(owner) == Some(0)
    }

    /// The first path to claim a call has it; that path may claim it again.
    /// Creating the file exclusively settles commands that run in parallel.
    fn claim(&self, path: &Path) -> std::io::Result<bool> {
        let Some(call) = &self.call else {
            return Ok(false);
        };
        if !self.may_create() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let claims = self.state()?.join(GUARDS).join(CLAIMS);
        std::fs::create_dir_all(&claims)?;
        let claim = claims.join(&call.id);
        let wanted = path.as_os_str().as_bytes();
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&claim)
        {
            Ok(mut file) => {
                file.write_all(wanted)?;
                Ok(true)
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                // The winner may still be writing its path.
                for _ in 0..50 {
                    let held = std::fs::read(&claim)?;
                    if held == wanted {
                        return Ok(true);
                    }
                    if !wanted.starts_with(&held) {
                        return Ok(false);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    fn record(
        &self,
        result: RecordResult,
        program: Program,
        refusal: &Refusal,
    ) -> std::io::Result<()> {
        let guard = self.folder.as_deref().and_then(Path::file_name);
        let line = RecordLine {
            time: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            result,
            program: program.name().to_owned(),
            paths: refusal
                .paths
                .iter()
                .take(MAX_PATHS)
                .map(|path| path.to_string_lossy().into_owned())
                .collect(),
            protected: refusal.protected.to_string_lossy().into_owned(),
            reason: refusal.reason.clone(),
            working_folder: self
                .call
                .as_ref()
                .map(|call| call.working_folder.to_string_lossy().into_owned()),
            session_id: std::env::var(VAR_SESSION).ok(),
            tool_call_id: std::env::var(VAR_TOOL_CALL).ok(),
            call_id: self.call.as_ref().map(|call| call.id.clone()),
            // SAFETY: this only reads the id of the process group.
            process_group: Some(unsafe { libc::getpgrp() }),
            revision: self.settings.revision.clone(),
            guard: guard.map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
        };
        let mut text = serde_json::to_vec(&line)?;
        text.push(b'\n');
        let mut file = open_record(self.state()?, self.may_create())?;
        // One append per line, so parallel refusals never mix.
        if file.write(&text)? == text.len() {
            Ok(())
        } else {
            Err(std::io::Error::new(ErrorKind::WriteZero, "short write"))
        }
    }
}

/// The record in `state`, to add a line to it.
pub(super) fn open_record(state: &Path, create: bool) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .append(true)
        .create(create)
        .mode(0o600)
        .open(state.join(RECORD))
}

/// `<state>/ocean` for a guard folder at `<state>/ocean/delete-guard/<name>`.
fn state_of(folder: &Path) -> Option<&Path> {
    folder.parent()?.parent()
}

/// The built-in protection, for a guard whose settings file is unreadable.
fn built_in_settings(folder: Option<&Path>) -> Settings {
    let var = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    let mut protected = Protected::built_in(
        [account_home(), var(VAR_HOME)].into_iter().flatten(),
        [var("XDG_CONFIG_HOME"), var("XDG_STATE_HOME")]
            .into_iter()
            .flatten(),
    );
    protected.locked.extend(var(VAR_CONFIG));
    protected
        .locked
        .extend(folder.and_then(state_of).map(Path::to_path_buf));
    Settings {
        revision: "unknown".to_owned(),
        protected,
    }
}

fn call_from_env() -> Option<Call> {
    let id = std::env::var(VAR_CALL).ok()?;
    let plain = id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    if id.is_empty() || id.len() > 64 || !plain {
        return None;
    }
    let nanos: u64 = std::env::var(VAR_STARTED).ok()?.parse().ok()?;
    let working_folder = PathBuf::from(std::env::var_os(VAR_FOLDER)?);
    working_folder.is_absolute().then(|| Call {
        id,
        working_folder,
        started: UNIX_EPOCH + Duration::from_nanos(nanos),
    })
}

/// Replace this process with the real program.
fn run_real(program: Program, args: &[OsString]) -> i32 {
    let name = program.name();
    let mut behind = std::env::var(VAR_BEHIND).unwrap_or_default();
    // Only a wrapper starts `rm` below `rm`. A real `find` can do that too, for
    // example in a script that calls itself for each folder in a folder.
    let rounds = match program {
        Program::Rm | Program::Unlink | Program::Mv => 1,
        Program::Find | Program::Rsync => 64,
    };
    // One wrapper can have several names, and going through it as `find` says
    // nothing about `rm`.
    let entry = |file: &str| format!("{name}:{file}");
    let passed = |file: &str| {
        let entry = entry(file);
        behind.split(' ').filter(|other| *other == entry).count() >= rounds
    };
    let path = std::env::var_os("PATH");
    let Some(real) = find_real(OsStr::new(name), path, passed) else {
        say(&format!("ocean: {name}: command not found"));
        return 127;
    };
    behind.push(' ');
    behind.push_str(&entry(&file_id(&real).unwrap_or_default()));
    // Some systems ship one program that acts by its name, so pass the plain
    // name rather than the path.
    let mut command = std::process::Command::new(real);
    command.arg0(name).args(args);
    command.env(VAR_BEHIND, behind.trim_start());
    command.env_remove(VAR_DESTINATION);
    if program == Program::Rsync {
        command.envs(rsync_destination(args).map(|path| (VAR_DESTINATION, path)));
    }
    let error = command.exec();
    say(&format!("ocean: {name}: {error}"));
    126
}

/// What tells a file from any other, whatever name it is started by.
fn file_id(file: &Path) -> Option<String> {
    let meta = std::fs::metadata(file).ok()?;
    Some(format!("{}:{}", meta.dev(), meta.ino()))
}

/// The next program called `name` on `PATH`, then in `/bin` and `/usr/bin`.
/// Every guard folder is skipped, so two guards never call each other.
/// `passed` says which files to skip on `PATH`: a wrapper that itself runs the
/// next `rm` finds the guard, which must not start the wrapper again.
pub(super) fn find_real(
    name: &OsStr,
    path: Option<OsString>,
    passed: impl Fn(&str) -> bool,
) -> Option<PathBuf> {
    let own = file_id(&own_program());
    let usable = |folder: &Path| {
        let file = folder.join(name);
        let runs = std::fs::metadata(&file)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
        (runs && !folder.join(MARKER).exists() && file_id(&file) != own).then_some(file)
    };
    let path = path.map(OsString::into_vec).unwrap_or_default();
    path.split(|byte| *byte == b':')
        .filter_map(|folder| match folder {
            b"" => usable(Path::new(".")),
            folder => usable(Path::new(OsStr::from_bytes(folder))),
        })
        .find(|file| !file_id(file).is_some_and(|id| passed(&id)))
        .or_else(|| usable(Path::new("/bin")))
        .or_else(|| usable(Path::new("/usr/bin")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `sudo rm` runs the guard as root, in a guard folder of another user.
    #[test]
    fn a_guard_that_runs_as_root_leaves_no_file_of_its_own() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("ocean/delete-guard/test-1");
        std::fs::create_dir_all(&folder).unwrap();
        // SAFETY: this only reads the process's user id.
        if unsafe { libc::geteuid() } == 0 {
            std::os::unix::fs::chown(&folder, Some(1), None).unwrap();
        }
        let mut guard = Guard {
            settings: built_in_settings(Some(&folder)),
            folder: Some(folder),
            call: Some(Call {
                id: "call".to_owned(),
                working_folder: temp.path().to_path_buf(),
                started: UNIX_EPOCH,
            }),
            user: 0,
        };
        let record = temp.path().join("ocean").join(RECORD);
        let claims = temp.path().join("ocean").join(GUARDS).join(CLAIMS);
        let refusal = one_file_refusal(Program::Rm, Path::new("/x"));

        guard
            .record(RecordResult::Refused, Program::Rm, &refusal)
            .unwrap_err();
        guard.claim(Path::new("/x")).unwrap_err();
        assert!(!record.exists() && !claims.exists());

        // The daemon creates the record, so root can add to it.
        std::fs::write(&record, "").unwrap();
        guard
            .record(RecordResult::Refused, Program::Rm, &refusal)
            .unwrap();
        let text = std::fs::read_to_string(&record).unwrap();
        assert_eq!(text.lines().count(), 1);

        // Any other user creates what is missing.
        std::fs::remove_file(&record).unwrap();
        guard.user = 1;
        guard
            .record(RecordResult::Refused, Program::Rm, &refusal)
            .unwrap();
        assert!(guard.claim(Path::new("/x")).unwrap());
        assert!(record.exists() && claims.join("call").exists());
    }
}
