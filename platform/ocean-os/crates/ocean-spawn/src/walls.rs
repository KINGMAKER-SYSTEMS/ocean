//! A wall around what a model starts. The program and everything it starts can write
//! only to its project and to a few folders of tools, and cannot read the places where
//! logins are. The operating system holds the wall, so it counts for every program and
//! for every way to write a path.
//!
//! [`behind`] sets the wall of a piece of work, and [`command`](crate::command) puts it
//! around each program that a model chooses in there. macOS has `sandbox-exec` for this
//! and Linux `bwrap`. Without a wall a program starts as it always did.
//!
//! macOS takes the variables that begin with `DYLD_` from every program of its own, so a
//! program behind a wall does not get them.
//!
//! A blocking wall changes two more things. On macOS a program with the rights of
//! another user, such as `ps` or `sudo`, does not start, and neither does one that
//! builds a sandbox of its own. On Linux a program that a signal ended has an exit code
//! above 128.

#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use ocean_core::private_files::PRIVATE_FOLDERS;

#[cfg(target_os = "linux")]
#[path = "walls/linux.rs"]
mod system;
#[cfg(target_os = "macos")]
#[path = "walls/macos.rs"]
mod system;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[path = "walls/none.rs"]
mod system;

/// Folders under home where build tools keep what they download. A program outside the
/// wall may run what is in them, so none is here that holds whole programs or settings.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const CACHES: &[&str] = &[
    ".bun/install/cache",
    ".cache/go-build",
    ".cache/node",
    ".cache/pip",
    ".cache/pnpm",
    ".cache/uv",
    ".cache/yarn",
    ".cargo/.global-cache",
    ".cargo/.global-cache-journal",
    ".cargo/.package-cache",
    ".cargo/.package-cache-mutate",
    ".cargo/git",
    ".cargo/registry",
    ".gradle/caches",
    ".local/share/pnpm/store",
    ".m2/repository",
    ".npm",
    ".yarn/berry",
    "Library/Caches/Yarn",
    "Library/Caches/go-build",
    "Library/Caches/node",
    "Library/Caches/org.swift.swiftpm",
    "Library/Caches/pip",
    "Library/Caches/pnpm",
    "Library/Developer/Xcode/DerivedData",
    "Library/pnpm/store",
    "go/pkg/mod",
];

/// How the entries of a temporary folder begin in which a program that runs outside the
/// wall waits for commands: a terminal, a login agent, a screen or an editor.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const DOORS_IN_TEMP: &[&str] = &[
    ".X11-unix",
    "com.apple.launchd.",
    "ssh-",
    "tmux-",
    "vscode-",
];

/// A program that is never there. Where a wall cannot be built, it stands for the
/// sandbox, so that the start fails.
#[cfg(not(target_os = "macos"))]
const NO_SANDBOX: &str = "/dev/null/no-sandbox-for-this-wall";

/// What a wall does with what it forbids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Let it happen, and write it into the log of the system. Only macOS can, and
    /// elsewhere there is no wall in this mode.
    Record,
    /// Refuse it. Where there is no sandbox, or one that cannot do all that the wall
    /// asks for, the program does not start.
    Block,
}

/// What a program can connect to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    Open,
    /// Only this computer. Linux cannot do that.
    Local,
    None,
}

#[derive(Debug, Clone)]
pub struct Wall {
    pub mode: Mode,
    pub home: PathBuf,
    /// The folder of the work. If it is in a Git repository, all of that counts, and a
    /// folder that has home in it does not.
    pub project: PathBuf,
    /// What else may be read and written, even in a private place. On Linux only what
    /// is there already.
    pub writable: Vec<PathBuf>,
    /// Private places that may be read all the same, such as the login of one program.
    pub logins: Vec<PathBuf>,
    /// Private places besides [`PRIVATE_FOLDERS`].
    pub private: Vec<PathBuf>,
    pub network: Network,
    /// Ports of programs that would do outside the wall what they are asked to. Linux
    /// cannot close one while the network is open.
    pub closed_ports: Vec<u16>,
    /// Says in the log of the system whose wall it was.
    pub tag: String,
}

tokio::task_local! {
    static WALL: Option<Arc<Wall>>;
}

/// Do `work`, with `wall` around each program that a model starts in it.
pub async fn behind<T>(wall: Option<Wall>, work: impl Future<Output = T>) -> T {
    WALL.scope(wall.map(Arc::new), work).await
}

/// Call `start`. The commands that it makes may also write `file`, if there is a wall.
pub fn may_write<T>(file: &Path, start: impl FnOnce() -> T) -> T {
    let wall = here().map(|wall| {
        if wall.mode == Mode::Block && cfg!(target_os = "linux") {
            // It has to be there. If this fails, the command cannot write it either.
            let _ = std::fs::File::create_new(file);
        }
        let mut wall = Arc::unwrap_or_clone(wall);
        wall.writable.push(file.to_owned());
        Arc::new(wall)
    });
    within(wall, start)
}

/// The wall of this task.
pub(crate) fn here() -> Option<Arc<Wall>> {
    WALL.try_with(Clone::clone).ok().flatten()
}

pub(crate) fn within<T>(wall: Option<Arc<Wall>>, work: impl FnOnce() -> T) -> T {
    WALL.sync_scope(wall, work)
}

/// A command that will run `program` behind the wall of this task.
pub(crate) fn command(program: &OsStr) -> Command {
    let sandbox = here().map(|wall| wall.sandbox()).unwrap_or_default();
    let Some((sandbox, arguments)) = sandbox.split_first() else {
        return Command::new(program);
    };
    let mut command = Command::new(sandbox);
    command.args(arguments).arg(program);
    command
}

impl Wall {
    /// Whether this computer can record. The first call starts a program.
    pub fn can_record(&self) -> bool {
        system::can_record(self)
    }

    /// The program that builds this wall and its arguments, before the program that
    /// goes behind it.
    fn sandbox(&self) -> Vec<OsString> {
        if self.mode == Mode::Record && !self.can_record() {
            return Vec::new();
        }
        system::sandbox(self)
    }
}

/// The places of a wall, all without links.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug)]
struct Places {
    home: PathBuf,
    temp: Vec<PathBuf>,
    /// With `temp`.
    writable: Vec<PathBuf>,
    /// The private folders and what is open in them. One in another decides for what it
    /// holds, and it comes later here.
    private: BTreeMap<PathBuf, Access>,
    git: Git,
    /// The folders above what is fixed in `git`, as far as they are writable. Another
    /// one in the place of one of them would have another `.git`.
    held: Vec<PathBuf>,
}

/// What a program behind the wall can do with a place, whatever the folder around it says.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug, Clone, Copy)]
enum Access {
    None,
    Read,
    Write,
}

/// Git runs programs that its files name, for everybody who uses the repository later.
/// Nothing behind the wall may write these files or put others in their place.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug, Default)]
struct Git {
    /// `.git`, and the folder that it stands for. They stay where they are, but what is
    /// in the folder may change.
    fixed: Vec<PathBuf>,
    closed: Vec<PathBuf>,
    /// The state of a worktree, which is in one of the `closed` folders.
    state: Option<PathBuf>,
    closed_in_state: Vec<PathBuf>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Places {
    fn of(wall: &Wall) -> Self {
        let home = real(&wall.home);
        let has_home = |folder: &PathBuf| home.starts_with(folder);
        let mut temp: Vec<PathBuf> = system::temporary_folders()
            .iter()
            .map(|folder| real(folder))
            .filter(|folder| !has_home(folder))
            .collect();
        temp.sort_unstable();
        temp.dedup();

        let work = real(&wall.project);
        let project = work
            .ancestors()
            .take_while(|folder| !home.starts_with(folder))
            .find(|folder| folder.join(".git").symlink_metadata().is_ok())
            .unwrap_or(&work)
            .to_owned();
        let project = Some(project).filter(|project| !has_home(project));
        let (git, repository) = project.as_deref().map(Git::of).unwrap_or_default();

        let mut writable = temp.clone();
        writable.extend(CACHES.iter().map(|cache| real(&home.join(cache))));
        writable.extend(project.into_iter().chain(repository));

        // Both the name and what a link there leads to.
        let folders = PRIVATE_FOLDERS.iter().map(|name| home.join(name));
        let folders = folders.chain(wall.private.iter().cloned());
        let folders: Vec<PathBuf> = folders.flat_map(|it| [real(&it), it]).collect();
        let is_private = |place: &&PathBuf| folders.iter().any(|folder| place.starts_with(folder));
        let open = writable.iter().filter(is_private).cloned();
        let open = open.chain(wall.writable.iter().map(|place| real(place)));
        let logins = wall.logins.iter().map(|place| real(place));
        // The last one counts for a place that is here twice.
        let mut private = BTreeMap::new();
        private.extend(folders.iter().map(|folder| (folder.clone(), Access::None)));
        private.extend(logins.map(|place| (place, Access::Read)));
        private.extend(open.map(|place| (place, Access::Write)));

        let is_writable = |place: &&Path| writable.iter().any(|folder| place.starts_with(folder));
        let above = git.fixed.iter().flat_map(|place| place.ancestors().skip(1));
        let mut held: Vec<PathBuf> = above.filter(is_writable).map(Path::to_owned).collect();
        held.retain(|folder| !temp.contains(folder));
        held.sort_unstable();
        held.dedup();

        Self {
            home,
            temp,
            writable,
            private,
            git,
            held,
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Git {
    /// What is closed for the repository of `project`, and its folder if that is outside
    /// the project.
    fn of(project: &Path) -> (Self, Option<PathBuf>) {
        let dot_git = project.join(".git");
        let Ok(kind) = dot_git.symlink_metadata() else {
            return Default::default();
        };
        let mut git = Self {
            fixed: vec![dot_git.clone()],
            ..Self::default()
        };
        let worktree = kind.is_file().then(|| worktree(&dot_git)).flatten();
        let folder = match &worktree {
            Some((folder, state)) => {
                git.closed_in_state = ["commondir", "gitdir", "config.worktree"]
                    .map(|name| state.join(name))
                    .into();
                git.state = Some(state.clone());
                git.fixed.push(folder.clone());
                folder
            }
            None if kind.is_dir() => &dot_git,
            None => return (git, None),
        };
        git.closed = ["config", "config.worktree", "hooks", "modules", "worktrees"]
            .map(|name| folder.join(name))
            .into();
        (git, worktree.map(|(folder, _)| folder))
    }
}

/// The common Git folder of a worktree and the one with its state. A program behind the
/// wall can have written `.git`, so the repository has to know the worktree too: that is
/// in a file outside, which such a program cannot write.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn worktree(dot_git: &Path) -> Option<(PathBuf, PathBuf)> {
    let beside = |file: &Path, target: String| Some(real(&file.parent()?.join(target)));
    let state = first_line(dot_git)?;
    let state = beside(dot_git, state.strip_prefix("gitdir:")?.trim().to_owned())?;
    let common = state.join("commondir");
    let common = beside(&common, first_line(&common)?)?;
    let back = state.join("gitdir");
    let back = beside(&back, first_line(&back)?)?;
    let known = state.parent() == Some(&common.join("worktrees")) && back == real(dot_git);
    known.then_some((common, state))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn first_line(file: &Path) -> Option<String> {
    use std::io::Read;
    // Opening a pipe would wait for its other end.
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    let file = std::fs::File::open(file).ok()?;
    file.take(16 * 1024).read_to_string(&mut text).ok()?;
    text.lines().next().map(str::to_owned)
}

/// `path` without links, as far as it is there.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn real(path: &Path) -> PathBuf {
    let found = path.ancestors().find_map(|there| {
        let rest = path.strip_prefix(there).ok()?;
        Some(there.canonicalize().ok()?.join(rest))
    });
    // Without the slash at the end that an empty `rest` leaves.
    found.as_deref().unwrap_or(path).components().collect()
}
