//! What happens to the store between turns: calls that a stopped process left
//! open, and old data.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use super::record::UNDO;
use super::repository::Repository;
use super::take_back::waiting_folder;
use super::{RecordedCall, UndoError, UndoStore};

/// Why nobody knows what a call did that ran when Ocean stopped.
const CUT_OFF: &str = "Ocean stopped before this call ended";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const KEEP: Duration = Duration::from_secs(14 * DAY.as_secs());
/// Packing a large project takes a while, but nothing waits for it.
const PACK_TIME_LIMIT: Duration = Duration::from_secs(30 * 60);
/// No Git holds a lock this long.
const OLD_LOCK: Duration = Duration::from_secs(10 * 60);

impl UndoStore {
    pub(super) fn repositories(&self) -> std::io::Result<Vec<Repository>> {
        let mut repositories = Vec::new();
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() && entry.file_name() != "tmp" {
                repositories.push(Repository {
                    path: entry.path(),
                    program: self.program.clone(),
                });
            }
        }
        Ok(repositories)
    }

    /// Ends the calls that a stopped process left open, with their folders as
    /// they are now. They are marked `unsure`: what happened to a folder since
    /// then may be somebody else's work. When it is another daemon's call that
    /// still runs, that daemon writes it again as soon as it ends.
    ///
    /// Run this again after [`OLD_LOCK`]. A lock that is younger may belong to a
    /// Git that still runs, and it can keep a call open. The files that a save left
    /// beside its targets are not removed before that either.
    pub async fn recover(&self) -> Result<(), UndoError> {
        let mut cut_off = HashSet::new();
        for repository in self.repositories()? {
            let path = repository.path.clone();
            tokio::task::spawn_blocking(move || remove_old_locks(&path)).await?;
            let calls = repository.calls("refs/undo").await.unwrap_or_else(|why| {
                tracing::warn!(%why, "a project's undo data cannot be read");
                Vec::new()
            });
            for call in calls {
                if call.record.unsure.as_deref() == Some(CUT_OFF) {
                    cut_off.insert(call.record.folder.clone());
                }
                if call.has_ended() || call.n >= self.opened {
                    continue;
                }
                if let Err(why) = self.end_unsure(call).await {
                    tracing::warn!(%why, "a call that Ocean left open could not be ended");
                }
            }
        }
        for folder in cut_off {
            if let Err(why) = self.snapshot(&folder).await {
                tracing::debug!(%why, "a project was not searched for unfinished files");
            }
        }
        Ok(())
    }

    async fn end_unsure(&self, call: RecordedCall) -> Result<(), UndoError> {
        let RecordedCall {
            mut record,
            repository,
            start,
            ..
        } = call;
        record.unsure = Some(CUT_OFF.into());
        let copied = match self.folder(&record.folder).await {
            Ok(folder) if folder.repository.path == repository.path => {
                if record.tool == UNDO {
                    let waiting = folder.root.join(waiting_folder(call.turn));
                    match std::fs::remove_dir_all(waiting) {
                        Err(error) if error.kind() != ErrorKind::NotFound => {
                            tracing::warn!(%error, "files of an undo were left in the project");
                        }
                        _ => {}
                    }
                }
                Arc::new(folder).copy().await.ok()
            }
            _ => None,
        };
        let tree = match copied {
            Some(copy) => {
                record.head_after = copy.snapshot.head;
                copy.snapshot.tree
            }
            // The folder is gone, so nobody knows what the call did.
            None => format!("{start}^{{tree}}"),
        };
        let end = repository.commit(&tree, Some(&start), &record).await?;
        let name = format!("refs/undo/{}/{}/{}", call.session, call.turn, call.n);
        repository.set_ref(&name, Some(&end)).await
    }

    /// The bytes that the store takes on disk.
    pub async fn size(&self) -> Result<u64, UndoError> {
        let root = self.root.clone();
        Ok(tokio::task::spawn_blocking(move || size_of(&root)).await??)
    }

    /// Drops the calls and the copies of folders that are older than 14 days.
    /// When the rest needs more than `limit` bytes, younger ones go too, the
    /// oldest first, but never those of the last day. Returns the size.
    pub async fn clean(&self, limit: u64) -> Result<u64, UndoError> {
        let _alone = self.cleaning.lock().await;
        for entry in std::fs::read_dir(self.root.join("tmp"))? {
            let path = entry?.path();
            if changed(&path) < SystemTime::now() - DAY {
                std::fs::remove_dir_all(path)?;
            }
        }
        let repositories = self.repositories()?;
        let mut keep = KEEP;
        while drop_older(&repositories, keep).await.needed > limit && keep > DAY {
            keep = (keep / 2).max(DAY);
        }
        pack_all(&repositories).await?;
        self.size().await
    }

    /// Drops what is older than `keep`, or than 14 days, but never what the last day
    /// changed. Returns how many bytes [`pack`](Self::pack) can free then, of which
    /// it leaves those of the last hour.
    pub async fn shorten(&self, keep: Duration) -> Result<u64, UndoError> {
        let _alone = self.cleaning.lock().await;
        let rest = drop_older(&self.repositories()?, keep.clamp(DAY, KEEP)).await;
        Ok(rest.unused)
    }

    /// Frees what has no name any more. Only once after everything old is dropped:
    /// packing writes all that is still needed, and Git frees nothing that was
    /// written in the last hour.
    pub async fn pack(&self) -> Result<(), UndoError> {
        let _alone = self.cleaning.lock().await;
        pack_all(&self.repositories()?).await
    }
}

/// The bytes of the objects in the store.
#[derive(Default)]
struct Rest {
    needed: u64,
    unused: u64,
}

/// Counts nothing of a repository that cannot be read.
async fn drop_older(repositories: &[Repository], keep: Duration) -> Rest {
    let mut rest = Rest::default();
    for repository in repositories {
        match drop_before(repository, SystemTime::now() - keep).await {
            Ok(of_this) => {
                rest.needed += of_this.needed;
                rest.unused += of_this.unused;
            }
            Err(why) => tracing::warn!(%why, "old undo data could not be dropped"),
        }
    }
    rest
}

/// Goes on after one that cannot be packed, and fails then.
async fn pack_all(repositories: &[Repository]) -> Result<(), UndoError> {
    let mut packed = Ok(());
    for repository in repositories {
        if let Err(why) = pack(repository).await {
            tracing::warn!(%why, "undo data could not be packed");
            packed = Err(why);
        }
    }
    packed
}

/// A Git that is killed leaves its locks behind. Then nothing can change that ref
/// any more, or drop any, or pack the repository.
fn remove_old_locks(folder: &Path) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        let name = name.to_string_lossy();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            // The folders with two letters hold the objects, often very many.
            if name.len() > 2 {
                remove_old_locks(&path);
            }
        } else if (name.ends_with(".lock") || name == "packed-refs.new")
            && changed(&path) < SystemTime::now() - OLD_LOCK
        {
            if let Err(error) = std::fs::remove_file(&path) {
                tracing::warn!(%error, "an old lock in the undo data cannot be removed");
            }
        }
    }
}

/// Drops the names of everything from before `cutoff`.
async fn drop_before(repository: &Repository, cutoff: SystemTime) -> Result<Rest, UndoError> {
    let since_1970 = cutoff.duration_since(SystemTime::UNIX_EPOCH);
    let oldest = since_1970.map_or(0, |time| time.as_millis() as u64);
    let calls = repository.git().args(["for-each-ref", "refs/undo"]);
    let calls = calls.args(["--format=%(refname)"]).run().await?;
    let mut updates = String::new();
    for call in String::from_utf8_lossy(&calls.stdout).lines() {
        let began = call.rsplit('/').next().and_then(|n| n.parse::<u64>().ok());
        if began.is_none_or(|began| began < oldest) {
            updates += &format!("delete {call}\n");
        }
    }
    let folders = std::fs::read_dir(repository.path.join("folders"));
    for folder in folders.into_iter().flatten() {
        let folder = folder?;
        let (path, name) = (folder.path(), folder.file_name());
        let name = format!("refs/folders/{}", name.to_string_lossy());
        // An index names files that no call may name any more. Without a ref they
        // would be freed, and the next copy would have to start from scratch.
        let tree = match changed(&path) >= cutoff {
            true => tree_of(repository, &path.join("index")).await.ok(),
            false => None,
        };
        updates += &match tree {
            Some(tree) => format!("update {name} {tree}\n"),
            None => {
                std::fs::remove_dir_all(path)?;
                format!("delete {name}\n")
            }
        };
    }
    let update = repository.git().args(["update-ref", "--stdin"]);
    update.input(updates).run().await?;
    let needed = repository.git().args(["rev-list", "--objects", "--all"]);
    let needed = needed.args(["--disk-usage"]).line().await?;
    let objects = repository.path.join("objects");
    let stored = tokio::task::spawn_blocking(move || size_of_objects(&objects)).await??;
    let needed = needed.parse().unwrap_or(stored);
    let unused = stored.saturating_sub(needed);
    Ok(Rest { needed, unused })
}

/// Packs a repository and frees what has no name any more.
async fn pack(repository: &Repository) -> Result<(), UndoError> {
    let any = repository.git().args(["for-each-ref", "--count=1"]);
    // A new repository may be waiting for its first copy.
    let unused = changed(&repository.path.join("HEAD")) < SystemTime::now() - DAY;
    if any.line().await?.is_empty() && unused {
        return Ok(std::fs::remove_dir_all(&repository.path)?);
    }
    // A copy that is being made may already use something without a name.
    let pack = repository.git().setting("pack.threads=1");
    let pack = pack.args(["gc", "--quiet", "--prune=1.hour.ago"]);
    pack.time_limit(PACK_TIME_LIMIT).run().await?;
    // One that was killed can have left a pack without its index. No other removes it.
    for entry in std::fs::read_dir(repository.path.join("objects/pack"))? {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let unfinished = name.starts_with(".tmp-") && !path.with_extension("idx").exists();
        if unfinished && changed(&path) < SystemTime::now() - DAY {
            std::fs::remove_file(path)?;
        }
    }
    Ok(())
}

async fn tree_of(repository: &Repository, index: &Path) -> Result<String, UndoError> {
    let work = repository.scratch()?;
    let copy = work.path().join("index");
    std::fs::copy(index, &copy)?;
    let git = repository.git().env("GIT_INDEX_FILE", copy);
    git.args(["write-tree"]).line().await
}

/// When a file was last written, or something was last put into a folder.
fn changed(path: &Path) -> SystemTime {
    let changed = path.metadata().and_then(|meta| meta.modified());
    changed.unwrap_or_else(|_| SystemTime::now())
}

/// Without the indexes that Git keeps beside its packs: packing only writes them again.
fn size_of_objects(objects: &Path) -> std::io::Result<u64> {
    let entries = |folder: &Path| std::fs::read_dir(folder).into_iter().flatten().flatten();
    let is_loose = |name: &str| name.len() == 2;
    // A pack without a finished name may be one that Git writes now.
    let is_pack = |name: &str| name.starts_with("pack-") && name.ends_with(".pack");
    let loose = entries(objects).filter(|entry| entry.file_name().to_str().is_some_and(is_loose));
    let packs = entries(&objects.join("pack"));
    let packs = packs.filter(|entry| entry.file_name().to_str().is_some_and(is_pack));
    loose.chain(packs).map(|entry| size_of(&entry.path())).sum()
}

/// Skips what disappears meanwhile.
fn size_of(path: &Path) -> std::io::Result<u64> {
    let found = path.symlink_metadata().and_then(|meta| {
        if !meta.is_dir() {
            return Ok(allocated(&meta));
        }
        let entries = std::fs::read_dir(path)?;
        entries.map(|entry| size_of(&entry?.path())).sum()
    });
    match found {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(0),
        found => found,
    }
}

#[cfg(unix)]
fn allocated(meta: &std::fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::blocks(meta) * 512
}

#[cfg(not(unix))]
fn allocated(meta: &std::fs::Metadata) -> u64 {
    meta.len()
}
