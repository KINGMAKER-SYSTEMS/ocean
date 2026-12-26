//! A private record of what every tool call changes in a project, and the way to
//! take a turn back.
//!
//! Before and after each call that may write files, Ocean copies the project
//! folder into a bare Git repository of its own. The project is only read: its
//! branch, staging area, files, reflog and hooks stay as they are, and no
//! program that it configures runs. Only [`UndoStore::undo`] writes files into
//! it, and nothing else of it.
//!
//! Below the store's folder, which only the owner can read:
//!
//! - `<project>/` is one private repository, shared by all worktrees of that
//!   project. `tmp/` holds unfinished work.
//! - `<project>/folders/<folder>/index` is Git's list of one worktree's files. It
//!   makes the next copy fast.
//! - `refs/undo/<chat>/<turn>/<n>` is one call; `n` is when it began, in
//!   milliseconds. It names a commit whose parent holds the folder before the
//!   call and whose message is a [`Record`]. A commit without a parent is a call
//!   that has not ended.
//! - `refs/folders/<folder>` keeps the files that an index names through
//!   [`UndoStore::clean`].

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use ocean_spawn::folder::NoAnswer;
use serde::{Deserialize, Serialize};
use tokio_util::task::TaskTracker;
use uuid::Uuid;

mod changes;
mod files;
mod folder;
mod git;
mod keep;
mod plan;
mod record;
mod repository;
mod take_back;
#[cfg(all(test, unix))]
mod tests;

use folder::Shared;
use git::{Git, Program};
pub use plan::Refusal;
pub use record::{OpenCall, Record, RecordedCall, Recorder};
use repository::{write_attributes, Repository};

/// How many reasons why something was not recorded are kept.
const REASONS_KEPT: usize = 1_000;

/// Why something is not recorded, in words for the person who reads it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UndoError {
    #[error("this folder is not in a Git repository")]
    NoRepository,
    #[error("this is the home folder")]
    Home,
    #[error("this folder is private")]
    Private,
    #[error("this project has more than 50,000 files")]
    TooManyFiles,
    #[error("this project has more than 2 GB of files")]
    TooBig,
    #[error("Git is not installed")]
    NoGit,
    #[error("the first copy of this project is still being made")]
    StillCopying,
    #[error(transparent)]
    NoAnswer(#[from] NoAnswer),
    #[error("{0}")]
    Failed(String),
}

impl UndoError {
    /// True when trying again in the same turn would give the same answer.
    fn lasts(&self) -> bool {
        !matches!(
            self,
            Self::StillCopying | Self::NoAnswer(_) | Self::Failed(_)
        )
    }
}

impl From<std::io::Error> for UndoError {
    fn from(error: std::io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

impl From<tokio::task::JoinError> for UndoError {
    fn from(error: tokio::task::JoinError) -> Self {
        Self::Failed(error.to_string())
    }
}

/// Why a file is not in the copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    Ignored,
    TooLarge,
    Private,
    NestedRepository,
    /// Ocean may not read it, or its name is not valid text.
    Unreadable,
}

/// What is in the project but not in the copy, by path. The path of a folder
/// ends with `/` and stands for everything in it.
pub type LeftOut = BTreeMap<String, Why>;

/// A copy of a project folder at one moment.
#[derive(Debug, Clone)]
pub struct Snapshot {
    /// The id of the copy in the private repository.
    pub tree: String,
    /// The project's current commit, if it has one.
    pub head: Option<String>,
    pub left_out: LeftOut,
    marks: Marks,
    repository: Repository,
}

/// The size, and the time of the last change, of left-out files that are named one
/// by one and matter to people: large ones and those that may hold credentials.
type Marks = HashMap<String, (u64, SystemTime)>;

impl Snapshot {
    /// The left-out files that were written between this copy and a `later` one.
    fn rewritten(&self, later: &Snapshot) -> LeftOut {
        let differ = |path: &String| {
            let (old, new) = (self.marks.get(path), later.marks.get(path));
            old.is_some() && new.is_some() && old != new
        };
        let mut files = later.left_out.clone();
        files.retain(|path, _| differ(path));
        files
    }
}

/// The state of one file: its Git mode (which holds the executable bit and
/// tells a link from a file) and the id of its content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileState {
    pub mode: String,
    pub id: String,
}

/// A file that a call created (no `before`), deleted (no `after`) or changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub before: Option<FileState>,
    pub after: Option<FileState>,
}

/// Where the private repositories are kept, and what is being recorded now.
pub struct UndoStore {
    root: PathBuf,
    /// Folders that no project may be copied from: this store, and the other
    /// folders of the daemon itself.
    own: Vec<PathBuf>,
    program: Program,
    /// When this process opened the store. An open call that is older was left
    /// by a process that stopped.
    opened: u64,
    /// The number of the newest call.
    newest: AtomicU64,
    folders: Mutex<HashMap<PathBuf, Arc<Shared>>>,
    not_recorded: Mutex<VecDeque<NotRecorded>>,
    /// Calls that have ended and are being written down.
    ending: TaskTracker,
    /// Held while old data goes, because two Gits cannot pack one repository.
    cleaning: tokio::sync::Mutex<()>,
}

/// A turn in which something was not recorded.
#[derive(Clone)]
struct NotRecorded {
    session: Uuid,
    turn: Uuid,
    prompt: String,
    at: u64,
    why: UndoError,
}

impl UndoStore {
    /// Opens the store in the folder `root` and creates it if needed. `home` and
    /// `own`, the daemon's own folders, say what is private. Only a Unix system can
    /// take a turn back, so nothing is recorded elsewhere.
    pub fn open(root: &Path, home: &Path, own: &[PathBuf]) -> std::io::Result<Arc<Self>> {
        if !cfg!(unix) {
            return Err(std::io::ErrorKind::Unsupported.into());
        }
        let home = home.canonicalize()?;
        std::fs::create_dir_all(root.join("tmp"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?;
        }
        let root = root.canonicalize()?;
        let ending = TaskTracker::new();
        // `wait` on a closed tracker ends as soon as no task is left.
        ending.close();
        let opened = now();
        Ok(Arc::new(Self {
            own: own.iter().chain([&root]).cloned().collect(),
            root,
            program: Program {
                path: "git".into(),
                home,
            },
            opened,
            // No call of this process is older, even if the clock is set back.
            newest: AtomicU64::new(opened),
            folders: Mutex::default(),
            not_recorded: Mutex::default(),
            ending,
            cleaning: tokio::sync::Mutex::default(),
        }))
    }

    /// Copies the project folder around `cwd` as it is now.
    pub async fn snapshot(&self, cwd: &Path) -> Result<Snapshot, UndoError> {
        let folder = Arc::new(self.folder(cwd).await?);
        Ok(folder.copy().await?.snapshot)
    }

    /// Writes the files of `snapshot` into `dest`, a new or empty folder, and
    /// gives it Git data of its own with one commit.
    pub async fn export(&self, snapshot: &Snapshot, dest: &Path) -> Result<(), UndoError> {
        std::fs::create_dir_all(dest)?;
        if std::fs::read_dir(dest)?.next().is_some() {
            return Err(UndoError::Failed("the folder is not empty".into()));
        }
        let repository = &snapshot.repository;
        let commit = repository.git().args(["commit-tree", &snapshot.tree]);
        let commit = commit.args(["-m", "Copy of the project"]).line().await?;
        let git = || Git::own(&self.program, dest);
        let init = git().args(["init", "-q", "-b", "main", "--template="]);
        init.run().await?;
        write_attributes(&dest.join(".git"))?;
        // Names are kept as they are too. A Mac would show some of them as new.
        let names = git().args(["config", "core.precomposeUnicode", "false"]);
        names.run().await?;
        git()
            // Older versions of the protocol serve only commits that have a ref.
            .setting("protocol.version=2")
            .args(["fetch", "-q", "--no-tags", "--no-write-fetch-head"])
            .args([repository.path.as_os_str(), commit.as_ref()])
            .run()
            .await?;
        let checkout = git().args(["reset", "-q", "--hard", &commit]);
        checkout.run().await.map(drop)
    }

    /// Records one turn of a chat that works in `cwd`. The first line of `prompt`
    /// names the turn.
    pub fn recorder(
        self: &Arc<Self>,
        session: Uuid,
        turn: Uuid,
        cwd: &Path,
        prompt: &str,
    ) -> Arc<Recorder> {
        Recorder::new(self.clone(), session, turn, cwd, prompt, Vec::new())
    }

    /// The recorded calls of one chat, oldest first.
    pub async fn calls(&self, session: Uuid) -> Result<Vec<RecordedCall>, UndoError> {
        let history = self.history(session).await?;
        Ok(history.into_iter().map(|(call, _)| call).collect())
    }

    /// The recorded calls of one chat, oldest first, and the files that each of
    /// them changed.
    async fn history(&self, session: Uuid) -> Result<Vec<(RecordedCall, Vec<Change>)>, UndoError> {
        let mut history = Vec::new();
        for repository in self.repositories()? {
            match repository.history(session).await {
                Ok(calls) => history.extend(calls),
                // The other projects are fine. [`Self::off`] tells the chats of this one.
                Err(UndoError::Failed(why)) => {
                    tracing::warn!(%why, "a project's undo data cannot be read");
                }
                Err(why) => return Err(why),
            }
        }
        history.sort_by_key(|(call, _)| call.n);
        Ok(history)
    }

    /// The last reason why something in a turn was not recorded. Only recent
    /// ones are known.
    pub fn not_recorded(&self, turn: Uuid) -> Option<UndoError> {
        let reasons = lock(&self.not_recorded);
        let last = reasons.iter().rev().find(|reason| reason.turn == turn);
        last.map(|reason| reason.why.clone())
    }

    /// Waits until every call that has ended is written down.
    pub async fn settle(&self) {
        self.ending.wait().await;
    }

    async fn settle_for(&self, limit: Duration) {
        let _ = tokio::time::timeout(limit, self.settle()).await;
    }

    fn note(&self, of: &Recorder, why: UndoError) {
        let mut reasons = lock(&self.not_recorded);
        let turn = of.turn;
        if reasons.iter().any(|r| r.turn == turn && r.why == why) {
            return;
        }
        if why.lasts() {
            tracing::debug!(%turn, %why, "the changes of a turn are not recorded");
        } else {
            tracing::warn!(%turn, %why, "a change could not be recorded");
        }
        reasons.push_back(NotRecorded {
            session: of.session,
            turn,
            prompt: of.prompt.clone(),
            at: now(),
            why,
        });
        if reasons.len() > REASONS_KEPT {
            reasons.pop_front();
        }
    }

    /// The number of a call that begins now: the time, but never the same twice.
    fn next_number(&self) -> u64 {
        let next = |newest: u64| now().max(newest + 1);
        let order = Ordering::Relaxed;
        let newest = self.newest.fetch_update(order, order, |n| Some(next(n)));
        newest.map_or_else(next, next)
    }
}

impl std::fmt::Debug for UndoStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut store = f.debug_struct("UndoStore");
        store.field("root", &self.root).finish_non_exhaustive()
    }
}

fn now() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
