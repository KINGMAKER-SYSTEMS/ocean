//! One private repository: the copies of one project, and the calls between them.

use std::path::{Path, PathBuf};

use tempfile::TempDir;
use uuid::Uuid;

use super::git::{Git, Program};
use super::{Change, FileState, Record, RecordedCall, UndoError};

#[derive(Debug, Clone)]
pub(super) struct Repository {
    pub(super) path: PathBuf,
    pub(super) program: Program,
}

impl Repository {
    /// Creates the repository if it is not there, and makes it ignore what the
    /// project's own Git data says, which is the text `ignored`.
    pub(super) async fn prepare(&self, ignored: &[u8]) -> Result<(), UndoError> {
        let list = self.path.join("info/exclude");
        if std::fs::read(&list).is_ok_and(|now| now == ignored) {
            return Ok(());
        }
        // Moved into place when complete, so that nobody sees half of it.
        let work = self.scratch()?;
        let new = work.path().join("new");
        if self.path.exists() {
            std::fs::write(&new, ignored)?;
            return Ok(std::fs::rename(new, list)?);
        }
        Git::own(&self.program, work.path())
            .args(["init", "-q", "--bare", "--template="])
            .args([&new])
            .run()
            .await?;
        write_attributes(&new)?;
        std::fs::write(new.join("info/exclude"), ignored)?;
        match std::fs::rename(&new, &self.path) {
            // Another chat was faster.
            Err(_) if list.exists() => Ok(()),
            moved => Ok(moved?),
        }
    }

    pub(super) fn git(&self) -> Git {
        Git::own(&self.program, &self.path).env("GIT_DIR", &self.path)
    }

    /// Git comparing the project folder `root` with `index`.
    pub(super) fn git_in(&self, root: &Path, index: &Path) -> Git {
        Git::own(&self.program, root)
            .env("GIT_DIR", &self.path)
            .env("GIT_WORK_TREE", root)
            .env("GIT_INDEX_FILE", index)
    }

    /// A folder for unfinished work, on the same disk as the repository.
    pub(super) fn scratch(&self) -> std::io::Result<TempDir> {
        TempDir::new_in(self.path.with_file_name("tmp"))
    }

    pub(super) async fn commit(
        &self,
        tree: &str,
        parent: Option<&str>,
        record: &Record,
    ) -> Result<String, UndoError> {
        let message =
            serde_json::to_string(record).map_err(|error| UndoError::Failed(error.to_string()))?;
        let parent = parent.map(|parent| ["-p", parent]);
        self.git()
            .args(["commit-tree", tree])
            .args(parent.into_iter().flatten())
            .input(message)
            .line()
            .await
    }

    /// Makes `name` stand for `id`, or for nothing.
    pub(super) async fn set_ref(&self, name: &str, id: Option<&str>) -> Result<(), UndoError> {
        let git = match id {
            Some(id) => self.git().args(["update-ref", name, id]),
            None => self.git().args(["update-ref", "-d", name]),
        };
        git.run().await.map(drop)
    }

    /// The files that differ between two copies.
    pub(super) async fn diff(&self, before: &str, after: &str) -> Result<Vec<Change>, UndoError> {
        let diff = self.git().args(["diff-tree", "-r", "-z", before, after]);
        changes(&diff.run().await?.stdout)
    }

    /// The copy `base` with only `changes` made to it.
    pub(super) async fn tree_with(
        &self,
        base: &str,
        changes: &[Change],
    ) -> Result<String, UndoError> {
        let work = self.scratch()?;
        let git = || self.git().env("GIT_INDEX_FILE", work.path().join("index"));
        git().args(["read-tree", base]).run().await?;
        // Deleted files first: a new folder may have the name of one.
        let (gone, kept): (Vec<_>, Vec<_>) = changes.iter().partition(|c| c.after.is_none());
        let mut lines = String::new();
        for change in gone.into_iter().chain(kept) {
            let (mode, id) = match &change.after {
                Some(file) => (file.mode.as_str(), file.id.clone()),
                None => ("0", "0".repeat(base.len())),
            };
            lines += &format!("{mode} {id}\t{}\0", change.path);
        }
        git()
            .args(["update-index", "-z", "--index-info"])
            .input(lines)
            .run()
            .await?;
        git().args(["write-tree"]).line().await
    }

    /// The calls below the ref `prefix`, oldest first.
    pub(super) async fn calls(&self, prefix: &str) -> Result<Vec<RecordedCall>, UndoError> {
        let format = "--format=%(refname)%00%(objectname)%00%(parent)%00%(contents)%00";
        let refs = self.git().args(["for-each-ref", format, prefix]).run();
        let refs = String::from_utf8_lossy(&refs.await?.stdout).into_owned();
        let fields: Vec<&str> = refs.split('\0').map(str::trim).collect();
        let mut calls: Vec<_> = fields
            .chunks_exact(4)
            .filter_map(|call| self.call(call[0], call[1], call[2], call[3]))
            .collect();
        calls.sort_by_key(|call| call.n);
        Ok(calls)
    }

    fn call(&self, name: &str, id: &str, parent: &str, message: &str) -> Option<RecordedCall> {
        let mut parts = name.strip_prefix("refs/undo/")?.split('/');
        Some(RecordedCall {
            session: Uuid::parse_str(parts.next()?).ok()?,
            turn: Uuid::parse_str(parts.next()?).ok()?,
            n: parts.next()?.parse().ok()?,
            record: serde_json::from_str(message).ok()?,
            start: if parent.is_empty() { id } else { parent }.to_string(),
            end: (!parent.is_empty()).then(|| id.to_string()),
            repository: self.clone(),
        })
    }
}

/// Bytes go in and come out as they are: no line-end change, no filter.
pub(super) fn write_attributes(git_dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(git_dir.join("info"))?;
    std::fs::write(
        git_dir.join("info/attributes"),
        "* -text -filter -ident -working-tree-encoding\n",
    )
}

/// Reads the output of `git diff-tree -r -z`.
fn changes(output: &[u8]) -> Result<Vec<Change>, UndoError> {
    let unclear = || UndoError::Failed("Git described a change unclearly".into());
    let text = std::str::from_utf8(output).map_err(|_| unclear())?;
    let mut fields = text.split('\0');
    let mut changes = Vec::new();
    while let (Some(states), Some(path)) = (fields.next(), fields.next()) {
        // `:<old mode> <new mode> <old id> <new id> <letter>`
        let states: Vec<&str> = states.trim_start_matches(':').split(' ').collect();
        let [old_mode, new_mode, old_id, new_id, _] = states[..] else {
            return Err(unclear());
        };
        let state = |mode: &str, id: &str| {
            (mode != "000000").then(|| FileState {
                mode: mode.to_string(),
                id: id.to_string(),
            })
        };
        changes.push(Change {
            path: path.to_string(),
            before: state(old_mode, old_id),
            after: state(new_mode, new_id),
        });
    }
    Ok(changes)
}
