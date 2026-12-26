//! One private repository: the copies of one project, and the calls between them.

use std::collections::HashMap;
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
        let changes = changes(&diff.run().await?.stdout)?;
        Ok(changes.into_values().flatten().collect())
    }

    /// The files that each of these commits changed, by the id of the commit.
    pub(super) async fn changes_of(
        &self,
        commits: &[&str],
    ) -> Result<HashMap<String, Vec<Change>>, UndoError> {
        if commits.is_empty() {
            return Ok(HashMap::new());
        }
        let diff = self.git().args(["diff-tree", "--stdin", "-r", "-z"]);
        changes(&diff.input(commits.join("\n") + "\n").run().await?.stdout)
    }

    /// The calls of one chat, and the files that each of them changed.
    pub(super) async fn history(
        &self,
        session: Uuid,
    ) -> Result<Vec<(RecordedCall, Vec<Change>)>, UndoError> {
        let calls = self.calls(&format!("refs/undo/{session}")).await?;
        let ends: Vec<&str> = calls.iter().filter_map(|c| c.end.as_deref()).collect();
        let mut changes = self.changes_of(&ends).await?;
        let with_changes = |call: RecordedCall| {
            let changes = call.end.as_ref().and_then(|end| changes.remove(end));
            (call, changes.unwrap_or_default())
        };
        Ok(calls.into_iter().map(with_changes).collect())
    }

    /// The files of a copy.
    pub(super) async fn files(&self, tree: &str) -> Result<HashMap<String, FileState>, UndoError> {
        let list = self.git().args(["ls-tree", "-r", "-z", tree]).run().await?;
        let list = std::str::from_utf8(&list.stdout).map_err(|_| unclear())?;
        let files = list.split_terminator('\0').map(|file| {
            // `<mode> <type> <id>\t<path>`
            let (state, path) = file.split_once('\t')?;
            let mut state = state.split(' ');
            let (mode, id) = (state.next()?.to_string(), state.nth(1)?.to_string());
            Some((path.to_string(), FileState { mode, id }))
        });
        files.collect::<Option<_>>().ok_or_else(unclear)
    }

    /// Writes each of these files into the folder `dest` under its number.
    pub(super) async fn write_out(
        &self,
        files: impl Iterator<Item = (usize, &FileState)>,
        dest: &Path,
    ) -> Result<(), UndoError> {
        tokio::fs::create_dir_all(dest).await?;
        let lines = files.map(|(n, file)| format!("{} {}\t{n}\0", file.mode, file.id));
        let lines: String = lines.collect();
        if lines.is_empty() {
            return Ok(());
        }
        let work = self.scratch()?;
        let index = work.path().join("index");
        let git = || self.git_in(dest, &index);
        let list = git().args(["update-index", "-z", "--index-info"]);
        list.input(lines).run().await?;
        git().args(["checkout-index", "-a"]).run().await.map(drop)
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

fn unclear() -> UndoError {
    UndoError::Failed("Git described a change unclearly".into())
}

/// Reads the output of `git diff-tree -r -z`. Changes stand below the id of their
/// commit, or below "" when Git compared two copies.
fn changes(output: &[u8]) -> Result<HashMap<String, Vec<Change>>, UndoError> {
    let text = std::str::from_utf8(output).map_err(|_| unclear())?;
    let mut fields = text.split_terminator('\0');
    let mut changes = HashMap::<_, Vec<_>>::new();
    let mut commit = "";
    while let Some(field) = fields.next() {
        // `:<old mode> <new mode> <old id> <new id> <letter>`, then the path
        let Some(states) = field.strip_prefix(':') else {
            commit = field;
            continue;
        };
        let states: Vec<&str> = states.split(' ').collect();
        let ([old_mode, new_mode, old_id, new_id, _], Some(path)) = (&states[..], fields.next())
        else {
            return Err(unclear());
        };
        let state = |mode: &str, id: &str| {
            (mode != "000000").then(|| FileState {
                mode: mode.to_string(),
                id: id.to_string(),
            })
        };
        changes.entry(commit.to_string()).or_default().push(Change {
            path: path.to_string(),
            before: state(old_mode, old_id),
            after: state(new_mode, new_id),
        });
    }
    Ok(changes)
}
