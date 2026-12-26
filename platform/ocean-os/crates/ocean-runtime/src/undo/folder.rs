//! One project folder (a worktree), and how it is copied.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ocean_core::private_files::is_private_path;
use ocean_spawn::folder::read_in;
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, OwnedMutexGuard};

use super::git::{Git, Output};
use super::record::Running;
use super::repository::Repository;
use super::{lock, Change, LeftOut, Marks, Snapshot, UndoError, UndoStore, Why};
use crate::private_files::{is_within, PrivateFolders};
use crate::tools::save::{is_unfinished, remove_if_left_behind};

/// A project with more files than this is not recorded.
const MAX_FILES: usize = 50_000;
/// Nor is one that needs more new bytes than this in one copy.
const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// A larger file is left out.
const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// How long a project that was too large counts as too large.
const TOO_LARGE_FOR: Duration = Duration::from_secs(10 * 60);

/// What the chats that work in one folder have in common.
#[derive(Default)]
pub(super) struct Shared {
    /// Held while the folder is copied.
    pub(super) copies: Arc<tokio::sync::Mutex<Copies>>,
    /// The number of the last copy that was begun. The numbers put all copies of
    /// the folder in one order.
    pub(super) newest: AtomicU64,
    pub(super) calls: Mutex<Vec<Running>>,
    /// Told when the copy after a call is made, or will not be made.
    pub(super) copied: Notify,
}

/// What the copies of one folder have in common.
#[derive(Default)]
pub(super) struct Copies {
    /// The last copy that was made without an index. A file that is missing
    /// from it, but was in an older copy, may just be ignored now.
    pub(super) from_scratch: u64,
    /// Since when the folder is too large. Only a full listing can tell, which
    /// takes too long to make one in every turn.
    pub(super) too_large: Option<(Instant, UndoError)>,
}

/// A finished copy. The folder is not copied again while `copies` is held.
pub(super) struct Copy {
    pub(super) copies: OwnedMutexGuard<Copies>,
    pub(super) number: u64,
    pub(super) snapshot: Snapshot,
}

/// A project folder, as read when a turn first needs it.
pub(super) struct Folder {
    /// The top of the worktree, links resolved.
    pub(super) root: PathBuf,
    pub(super) repository: Repository,
    pub(super) shared: Arc<Shared>,
    /// Git's list of the files as of the last copy.
    index: PathBuf,
    settings: Vec<String>,
    /// The disk takes `a.txt` and `A.txt` for the same file.
    ignores_case: bool,
    /// What the project's own Git data says to ignore.
    ignored: Vec<u8>,
    /// Files that belong to the project although it ignores them.
    tracked: HashSet<String>,
    private_folders: PrivateFolders,
    /// The private folders inside `root`, as a copy names them.
    private: Vec<String>,
}

/// What has to change in the index, and what is not copied.
#[derive(Default)]
struct Listing {
    add: Vec<String>,
    remove: Vec<String>,
    left_out: LeftOut,
    marks: Marks,
    /// Git names an ignored folder as a whole until the index knows the tracked
    /// files in it.
    again: bool,
}

impl UndoStore {
    /// The project folder around `cwd`, or why Ocean records nothing there.
    pub(super) async fn folder(&self, cwd: &Path) -> Result<Folder, UndoError> {
        let place = Git::project(&self.program, cwd)
            .args(["rev-parse", "--show-toplevel", "--git-common-dir"])
            .run()
            .await
            .map_err(|error| match error {
                UndoError::Failed(why)
                    if why.contains("not a git repository") || why.contains("work tree") =>
                {
                    UndoError::NoRepository
                }
                other => other,
            })?;
        let place = String::from_utf8(place.stdout)
            .map_err(|_| UndoError::Failed("the folder's name is not valid text".into()))?;
        let at = cwd.to_owned();
        let read = read_in(cwd, move || {
            let mut place = place.lines().map(|line| at.join(line).canonicalize());
            let (Some(root), Some(common)) = (place.next(), place.next()) else {
                return Err(UndoError::NoRepository);
            };
            let (root, common) = (root?, common?);
            // A setting may put the project's files somewhere else.
            if !at.canonicalize()?.starts_with(&root) {
                return Err(UndoError::NoRepository);
            }
            let ignores_case = root.join(".GIT").symlink_metadata().is_ok();
            let ignored = std::fs::read(common.join("info/exclude")).unwrap_or_default();
            Ok((root, common, ignores_case, ignored))
        });
        let (root, common, ignores_case, ignored) = read.await??;

        let home = &self.program.home;
        if home.starts_with(&root) {
            return Err(UndoError::Home);
        }
        let private_folders = PrivateFolders::under(Some(home), &self.own);
        if private_folders.refuses(&root) {
            return Err(UndoError::Private);
        }
        let private = private_folders.below(&root);
        let depth = root.components().count();
        let private = private.iter().map(|folder| {
            let folder: PathBuf = folder.components().skip(depth).collect();
            as_git_names(&folder.to_string_lossy()) + "/"
        });

        // What the project and the user ignore is ignored here too. Git finds
        // the user's list by itself unless a setting moved it.
        let git = || Git::project(&self.program, &root);
        let user_list = git().args(["config", "--type=path", "--get", "core.excludesFile"]);
        let tracked = git().args(["ls-files", "-z", "-c", "-i", "--exclude-standard"]);
        let (user_list, tracked) = tokio::join!(user_list.line(), tracked.run());
        let mut settings = vec![
            "core.precomposeUnicode=false".to_string(),
            format!("core.ignoreCase={ignores_case}"),
        ];
        if let Ok(list) = user_list {
            settings.push(format!("core.excludesFile={list}"));
        }
        let tracked = tracked?.stdout;
        let tracked = tracked.split(|byte| *byte == 0).filter(|p| !p.is_empty());
        let tracked = tracked.filter_map(|p| String::from_utf8(p.to_vec()).ok());

        let repository = Repository {
            path: self.root.join(id_of(&common)),
            program: self.program.clone(),
        };
        let folder = repository.path.join("folders").join(id_of(&root));
        let shared = {
            let mut folders = lock(&self.folders);
            folders.retain(|_, shared| {
                let copies = shared.copies.try_lock();
                let too_large = copies.is_ok_and(|copies| copies.too_large.is_some());
                Arc::strong_count(shared) > 1 || too_large
            });
            folders.entry(root.clone()).or_default().clone()
        };
        Ok(Folder {
            root,
            repository,
            shared,
            index: folder.join("index"),
            settings,
            ignores_case,
            ignored,
            tracked: tracked.collect(),
            private: private.collect(),
            private_folders,
        })
    }
}

impl Folder {
    /// Copies the folder as it is now. Its branch, staging area and files are
    /// only read.
    pub(super) async fn copy(self: &Arc<Self>) -> Result<Copy, UndoError> {
        let mut copies = self.shared.copies.clone().lock_owned().await;
        let recent = |(since, _): &&(Instant, UndoError)| since.elapsed() < TOO_LARGE_FOR;
        if let Some((_, why)) = copies.too_large.as_ref().filter(recent) {
            return Err(why.clone());
        }
        copies.too_large = None;
        let number = self.shared.newest.fetch_add(1, Ordering::SeqCst) + 1;
        let mut from_scratch = !self.index.exists();
        let mut snapshot = self.copy_files(from_scratch).await;
        // The files moved under Git's hands, or the index is damaged.
        if let (Err(UndoError::Failed(why)), false) = (&snapshot, from_scratch) {
            tracing::debug!(%why, "copying a project folder again from scratch");
            from_scratch = true;
            snapshot = self.copy_files(from_scratch).await;
        }
        if let Err(why @ (UndoError::TooManyFiles | UndoError::TooBig)) = &snapshot {
            copies.too_large = Some((Instant::now(), why.clone()));
        }
        let snapshot = snapshot?;
        if from_scratch {
            copies.from_scratch = number;
        }
        Ok(Copy {
            copies,
            number,
            snapshot,
        })
    }

    async fn copy_files(self: &Arc<Self>, from_scratch: bool) -> Result<Snapshot, UndoError> {
        // The index is replaced only by a finished one: a copy that is stopped
        // leaves neither a lock nor half an index behind.
        self.repository.prepare(&self.ignored).await?;
        let work = self.repository.scratch()?;
        let index = work.path().join("index");
        if !from_scratch {
            copy_index(&self.index, &index)?;
        }
        let head = Git::project(&self.repository.program, &self.root)
            .args(["rev-parse", "--revs-only", "HEAD"])
            .line();
        let (head, listing) = tokio::try_join!(head, self.update(&index))?;
        let tree = self.git(&index).args(["write-tree"]).line().await?;
        if let Some(dir) = self.index.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::rename(&index, &self.index)?;
        Ok(Snapshot {
            tree,
            head: Some(head).filter(|head| !head.is_empty()),
            left_out: listing.left_out,
            marks: listing.marks,
            repository: self.repository.clone(),
        })
    }

    fn git(&self, index: &Path) -> Git {
        let git = self.repository.git_in(&self.root, index);
        self.settings.iter().fold(git, |git, s| git.setting(s))
    }

    /// Brings `index` up to date with the files and copies the changed ones.
    /// Returns the last listing, which says what is left out.
    async fn update(self: &Arc<Self>, index: &Path) -> Result<Listing, UndoError> {
        loop {
            let status = self
                .git(index)
                .args(["status", "--porcelain=v1", "-z", "--no-renames"])
                .args(["--untracked-files=all", "--ignored=matching"])
                .run()
                .await?;
            let folder = self.clone();
            let listing = tokio::task::spawn_blocking(move || folder.judge(status)).await??;
            let steps = [
                (&["--force-remove"][..], &listing.remove),
                (&["--add", "--remove", "--replace"], &listing.add),
            ];
            for (how, paths) in steps {
                if !paths.is_empty() {
                    let git = self.git(index).args(["update-index", "-z"]).args(how);
                    git.args(["--stdin"]).paths(paths).run().await?;
                }
            }
            if !listing.again {
                return Ok(listing);
            }
        }
    }

    /// Decides for every file that `git status` names whether it is copied.
    fn judge(&self, status: Output) -> Result<Listing, UndoError> {
        let mut listing = Listing::default();
        let mut leave_out = |path: String, why| {
            listing.left_out.insert(path, why);
        };
        for line in status.stderr.lines().filter(|line| !line.is_empty()) {
            // Files in a folder that cannot be read must not look new later. Any
            // other complaint may mean that the listing is wrong.
            let folder = line
                .strip_prefix("warning: could not open directory '")
                .and_then(|rest| rest.rsplit_once("/': "));
            match folder {
                Some((folder, _)) => leave_out(format!("{folder}/"), Why::Unreadable),
                None => return Err(UndoError::Failed(format!("Git: {line}"))),
            }
        }

        let mut unknown: HashSet<&str> = self.tracked.iter().map(String::as_str).collect();
        let mut files = 0;
        let mut to_check = Vec::new();
        for entry in status.stdout.split(|byte| *byte == 0) {
            let Some((state, path)) = entry.split_at_checked(3) else {
                continue;
            };
            let Ok(path) = std::str::from_utf8(path) else {
                leave_out(String::from_utf8_lossy(path).into(), Why::Unreadable);
                continue;
            };
            match state {
                b"!! " | b"?? " if Path::new(path).file_name().is_some_and(is_unfinished) => {
                    remove_if_left_behind(&self.root.join(path));
                }
                b"!! " if unknown.contains(path) => {}
                b"!! " => leave_out(path.into(), Why::Ignored),
                b"?? " if path.ends_with('/') => leave_out(path.into(), Why::NestedRepository),
                b"?? " => to_check.push((path, false)),
                b"AD " => listing.remove.push(path.into()),
                b"A  " => files += 1,
                _ => to_check.push((path, true)),
            }
            if state[0] == b'A' {
                unknown.remove(path);
            }
        }
        unknown.retain(|path| !self.is_behind_link(path));
        to_check.extend(unknown.iter().map(|path| (*path, false)));

        let mut bytes = 0;
        for (path, known) in to_check {
            let mut private = self.private.iter();
            let private = private.find(|f| is_within(Path::new(path), Path::new(f)));
            let size = match private {
                Some(_) => Err(Some(Why::Private)),
                None => self.may_copy(path),
            };
            match size {
                Ok(size) => {
                    files += 1;
                    bytes += size;
                    listing.again |= unknown.contains(path);
                    listing.add.push(path.into());
                }
                Err(why) => {
                    if let Some(why) = why {
                        leave_out(private.map_or_else(|| path.into(), String::clone), why);
                    }
                    if known {
                        listing.remove.push(path.into());
                    }
                }
            }
        }
        if files > MAX_FILES {
            return Err(UndoError::TooManyFiles);
        }
        if bytes > MAX_BYTES {
            return Err(UndoError::TooBig);
        }
        for (path, why) in &listing.left_out {
            let matters = match why {
                Why::Private | Why::TooLarge => true,
                Why::Ignored => is_private_path(Path::new(path)),
                Why::NestedRepository | Why::Unreadable => false,
            };
            if !matters || path.ends_with('/') {
                continue;
            }
            if let Ok(meta) = self.root.join(path).symlink_metadata() {
                let mark = (meta.len(), meta.modified()?);
                listing.marks.insert(path.clone(), mark);
            }
        }
        Ok(listing)
    }

    /// The size of a file that may be copied, or why not. `Err(None)` means that
    /// it is gone.
    fn may_copy(&self, path: &str) -> Result<u64, Option<Why>> {
        let full = self.root.join(path);
        if is_private_path(&full) {
            return Err(Some(Why::Private));
        }
        let meta = match full.symlink_metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => return Err(None),
            Err(_) => return Err(Some(Why::Unreadable)),
        };
        if meta.is_symlink() {
            return Ok(meta.len());
        }
        if meta.len() > MAX_FILE_BYTES {
            return Err(Some(Why::TooLarge));
        }
        if self.private_folders.is_own_hard_link(&full) {
            return Err(Some(Why::Private));
        }
        if !meta.is_file() || std::fs::File::open(&full).is_err() {
            return Err(Some(Why::Unreadable));
        }
        Ok(meta.len())
    }

    /// Such a file is not one of the project's: Git copies the link instead.
    fn is_behind_link(&self, path: &str) -> bool {
        let mut folders = Path::new(path).ancestors().skip(1);
        folders.any(|folder| self.root.join(folder).is_symlink())
    }

    /// `names` as `changes` spell them. On a disk that ignores case, the copies
    /// keep the old name of a file when only its case changes.
    pub(super) fn respell(&self, names: HashSet<String>, changes: &[Change]) -> HashSet<String> {
        if !self.ignores_case {
            return names;
        }
        let spelled = |name: String| {
            let lower = name.to_lowercase();
            let known = changes.iter().find(|c| c.path.to_lowercase() == lower);
            known.map_or(name, |change| change.path.clone())
        };
        names.into_iter().map(spelled).collect()
    }
}

/// `path`, links resolved, as Git names it in the project folder `root`. `None`
/// when it is outside.
pub(super) fn name_in(root: &Path, path: &Path) -> Option<String> {
    let path = path.strip_prefix(root).ok()?.to_str()?;
    Some(as_git_names(path))
}

fn as_git_names(path: &str) -> String {
    path.replace(std::path::MAIN_SEPARATOR, "/")
}

/// Git looks inside a file again when the file is as new as the index, so the
/// copy of an index must not look newer than the index.
fn copy_index(index: &Path, copy: &Path) -> std::io::Result<()> {
    let written = index.metadata()?.modified()?;
    std::fs::copy(index, copy)?;
    let copy = std::fs::File::options().write(true).open(copy)?;
    copy.set_modified(written)
}

/// The name of a folder in the store.
fn id_of(folder: &Path) -> String {
    let digest = Sha256::digest(folder.as_os_str().as_encoded_bytes());
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}
