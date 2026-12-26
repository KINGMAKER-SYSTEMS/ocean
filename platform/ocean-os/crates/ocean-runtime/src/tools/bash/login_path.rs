//! Finds programs as a login shell would, for commands that start without a shell.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use ocean_spawn::{folder::start_in, Group, Purpose};

use super::{guarded, read_capped, shell_command, MAX_CAPTURE_BYTES};
use crate::tools::delete_guard::Launch;

/// How long a search path is used before a login shell is asked again.
const KEPT_FOR: Duration = Duration::from_secs(10 * 60);

/// The files that a login shell reads, and the one that they usually read.
const SYSTEM_PROFILE: &str = "/etc/profile";
const PROFILES: [&str; 4] = [".bash_profile", ".bash_login", ".profile", ".bashrc"];

/// The search paths that login shells ended up with, and when.
static KNOWN: LazyLock<Mutex<HashMap<Login, (Instant, String)>>> = LazyLock::new(Mutex::default);

/// What a login shell's search path depends on.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Login {
    home: Option<OsString>,
    folder: Option<PathBuf>,
    /// The time and size of each profile that exists.
    profiles: Vec<Option<(SystemTime, u64)>>,
}

impl Login {
    fn new(folder: Option<&Path>) -> Self {
        let home = std::env::var_os("HOME");
        let own = home
            .iter()
            .flat_map(|home| PROFILES.map(|name| Path::new(home).join(name)));
        let profiles = std::iter::once(PathBuf::from(SYSTEM_PROFILE)).chain(own);
        let profiles = profiles.map(|path| {
            let file = path.metadata().ok()?;
            Some((file.modified().ok()?, file.len()))
        });
        Self {
            profiles: profiles.collect(),
            folder: folder.map(Path::to_path_buf),
            home,
        }
    }

    fn known_path(&self) -> Option<String> {
        let known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
        let (since, path) = known.get(self)?;
        (since.elapsed() < KEPT_FOR).then(|| path.clone())
    }

    fn keep(self, path: String) {
        let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
        known.retain(|_, (since, _)| since.elapsed() < KEPT_FOR);
        known.insert(self, (Instant::now(), path));
    }
}

/// The file of `program`, and the search path of a login shell in `folder`, which is
/// also right for what the program starts. A program with a `/` is a path from
/// `folder`. `Ok(None)` when it is not found, and an error when `limit` is over.
pub(super) async fn resolve(
    program: &str,
    folder: Option<&Path>,
    launch: Option<&Launch>,
    limit: Duration,
) -> Result<Option<(PathBuf, String)>, ()> {
    let locate = |path: String| {
        // The delete guard's programs come first, whatever the login files do.
        let path = launch.map_or(path.clone(), |launch| launch.search_path(&path));
        let file = find(program, folder, &path)?;
        Some((file, path))
    };
    let login = Login::new(folder);
    if let Some(found) = login.known_path().and_then(locate) {
        return Ok(Some(found));
    }
    let Some(path) = ask_login_shell(folder, launch, limit).await? else {
        return Ok(None);
    };
    login.keep(path.clone());
    Ok(locate(path))
}

fn find(program: &str, folder: Option<&Path>, path: &str) -> Option<PathBuf> {
    if program.contains('/') {
        return Some(folder.unwrap_or(Path::new("")).join(program));
    }
    path.split(':')
        .map(|entry| Path::new(entry).join(program))
        .find(|file| is_executable(file))
}

#[cfg(unix)]
fn is_executable(file: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    file.metadata()
        .is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(file: &Path) -> bool {
    file.is_file()
}

/// The search path after the login files. They can print something, and can define
/// functions with the names of builtins, so the shell says it twice, each time
/// through another builtin, and both answers must be the same.
async fn ask_login_shell(
    folder: Option<&Path>,
    launch: Option<&Launch>,
    limit: Duration,
) -> Result<Option<String>, ()> {
    let answer = |through: &str| {
        format!(
            r#"login_cwd=$({through} pwd -P) && {through} printf '\000%s\000%s\000' "$PATH" "$login_cwd""#
        )
    };
    let script = format!("{} && {}", answer(r"\builtin"), answer("command builtin"));
    let mut command = guarded(shell_command(script, Purpose::Probe), launch);
    command.stdin(Stdio::null());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::null());

    let started = match folder {
        Some(folder) => start_in(folder, command, Group::start).await,
        None => Group::start(&mut command),
    };
    let Ok((mut child, mut process_tree)) = started else {
        return Ok(None);
    };
    let Some(stdout) = child.stdout.take() else {
        return Ok(None);
    };
    let work = async {
        let printed = read_capped(stdout, MAX_CAPTURE_BYTES).await;
        (printed, child.wait().await)
    };
    let (printed, Ok(status)) = tokio::time::timeout(limit, work).await.map_err(drop)? else {
        return Ok(None);
    };
    process_tree.disarm();
    if !printed.complete() || !status.success() {
        return Ok(None);
    }
    Ok(read_answers(&printed.bytes))
}

fn read_answers(printed: &[u8]) -> Option<String> {
    let parts: Vec<&[u8]> = printed.rsplit(|byte| *byte == 0).take(7).collect();
    let [_, folder, path, _, first_folder, first_path, _] = parts[..] else {
        return None;
    };
    if (folder, path) != (first_folder, first_path) {
        return None;
    }
    absolute(
        std::str::from_utf8(path).ok()?,
        Path::new(std::str::from_utf8(folder).ok()?),
    )
}

/// `path` with every entry absolute. The login files can leave the shell in another
/// folder than the one that the program runs in, and an empty entry stands for the
/// shell's folder, as an empty search path does.
fn absolute(path: &str, folder: &Path) -> Option<String> {
    if !folder.is_absolute() {
        return None;
    }
    let mut entries = Vec::new();
    for entry in path.split(':') {
        if Path::new(entry).is_absolute() {
            entries.push(entry.to_owned());
            continue;
        }
        let entry = match entry {
            "" => folder.to_path_buf(),
            entry => folder.join(entry),
        };
        // An entry cannot have a colon.
        let entry = entry.to_str().filter(|entry| !entry.contains(':'))?;
        entries.push(entry.to_owned());
    }
    Some(entries.join(":"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Every login shell then adds a line to the file `count` in `home`.
    fn write_profile(home: &Path, path: &str) {
        let count = home.join("count");
        let text = format!("echo >>'{}'\nexport PATH='{path}'\n", count.display());
        std::fs::write(home.join(".bash_profile"), text).unwrap();
    }

    fn add_program(folder: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(folder).unwrap();
        let file = folder.join(name);
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        file
    }

    const LIMIT: Duration = Duration::from_secs(60);
    const TEST: &str = "tools::bash::login_path::tests::a_search_path_is_kept";

    /// `HOME` belongs to the whole process, so this runs in one of its own.
    #[test]
    fn a_search_path_is_kept() {
        if std::env::var_os("OCEAN_LOGIN_PATH_TEST").is_none() {
            let home = tempfile::tempdir().unwrap();
            write_profile(home.path(), "bin");
            let test = std::env::current_exe().unwrap();
            let mut command = ocean_spawn::command(test, Purpose::Program);
            command.args(["--exact", TEST, "--nocapture"]);
            command.env("OCEAN_LOGIN_PATH_TEST", "1");
            let status = command.env("HOME", home.path()).status().unwrap();
            assert!(status.success());
            return;
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        runtime.unwrap().block_on(keeps_a_search_path());
    }

    async fn keeps_a_search_path() {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let logins = || {
            let count = std::fs::read(home.join("count"));
            count.map_or(0, |lines| lines.len())
        };
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().canonicalize().unwrap();
        let one = add_program(&folder.join("bin"), "one");
        let find = async |name: &str| {
            let found = resolve(name, Some(&folder), None, LIMIT).await.unwrap();
            found.map(|(file, _)| file)
        };
        assert_eq!(find("one").await, Some(one.clone()));
        assert_eq!(logins(), 1);
        assert_eq!(find("one").await, Some(one.clone()));
        assert_eq!(logins(), 1, "the second call starts no login shell");

        // Installed since, in a folder that is already on the path.
        let two = add_program(&folder.join("bin"), "two");
        assert_eq!(find("two").await, Some(two.clone()));
        assert_eq!(logins(), 1);
        assert_eq!(find("three").await, None);
        assert_eq!(logins(), 2, "a missing program is looked for again");
        assert_eq!(find("./bin/one").await, Some(folder.join("./bin/one")));
        assert_eq!(logins(), 2);

        // A changed profile and another folder each have a path of their own.
        let three = add_program(&folder.join("more"), "three");
        write_profile(&home, "bin:more");
        assert_eq!(find("three").await, Some(three));
        assert_eq!(logins(), 3);
        let elsewhere = resolve("one", Some(&home), None, LIMIT).await.unwrap();
        assert_eq!(elsewhere, None);
        assert_eq!(logins(), 4);

        let login = Login::new(Some(&folder));
        let old = Instant::now().checked_sub(KEPT_FOR).unwrap();
        KNOWN.lock().unwrap().get_mut(&login).unwrap().0 = old;
        assert_eq!(find("one").await, Some(one));
        assert_eq!(logins(), 5, "an old path is not used");
    }

    #[test]
    fn both_answers_must_be_there_and_the_same() {
        let read = |text: &str| read_answers(text.as_bytes());
        let path = Some("/bin:/work/tools:/work".to_owned());
        let answer = "\0/bin:tools:\0/work\0";
        assert_eq!(read(&format!("hello{answer}{answer}")), path);
        assert_eq!(read(&format!("{answer}{answer}bye")), path);
        for wrong in [
            String::new(),
            "hello".to_owned(),
            answer.to_owned(),
            format!("hello\0/bin/echo\0{answer}"),
            format!("\0/other\0/work\0{answer}"),
            format!("\0/bin:tools:\0/other\0{answer}"),
        ] {
            assert_eq!(read(&wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn an_empty_search_path_is_the_folder_of_the_shell() {
        assert_eq!(absolute("", Path::new("/work")).unwrap(), "/work");
        assert_eq!(absolute("", Path::new("/wo:rk")), None);
        assert_eq!(absolute("/bin", Path::new("/wo:rk")).unwrap(), "/bin");
        assert_eq!(absolute("/bin", Path::new("work")), None);
    }
}
