//! What taking back some turns will write, decided without writing anything.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ocean_agent_sdk::undo::{LeftAlone, PlannedFile, UndoAction, UndoPlan};
use ocean_spawn::folder::{look_in_time, read_about, NoAnswer};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::folder::Folder;
use super::git::Git;
use super::record::WAIT;
use super::repository::Repository;
use super::{Change, FileState, Record, RecordedCall, UndoError, UndoStore, Why};

const LINK: &str = "120000";

const LATER: &str = "the same lines were changed later";
const REPLACED: &str = "it was deleted or replaced later";
const NOT_TEXT: &str = "it is not a text file, and it was changed later";
const SHARED: &str = "another chat may have changed it at the same time";
const NOT_COPIED: &str = "there is a file now that Ocean does not copy";
const BEHIND_LINK: &str = "its folder is a link now";
const IN_THE_WAY: &str = "something else is in its place now";

/// Why nothing was taken back.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("Ocean has no record of a change in this turn")]
    NotRecorded,
    #[error("these turns worked in different folders; take them back one at a time")]
    SeveralFolders,
    #[error("the project folder of this turn is gone")]
    FolderGone,
    #[error("there is nothing to take back")]
    Nothing,
    #[error("the project changed after this plan was made, so nothing was written")]
    Changed,
    #[error("nothing could be written: {0}")]
    NotWritten(String),
    #[error("this daemon keeps no undo record")]
    Off,
    #[error(transparent)]
    Store(#[from] UndoError),
}

impl From<NoAnswer> for Refusal {
    fn from(silent: NoAnswer) -> Self {
        Self::Store(silent.into())
    }
}

impl From<std::io::Error> for Refusal {
    fn from(error: std::io::Error) -> Self {
        Self::Store(error.into())
    }
}

/// A plan as the person sees it, and what it takes to carry it out.
pub(super) struct Plan {
    pub(super) shown: UndoPlan,
    pub(super) steps: Vec<Step>,
    pub(super) folder: Arc<Folder>,
    /// The first line of what the person wrote in the first of these turns.
    pub(super) prompt: String,
}

/// One file that is written or deleted.
#[derive(Debug, Clone, Serialize)]
pub(super) struct Step {
    pub(super) path: String,
    /// What the plan is made for.
    pub(super) now: Option<FileState>,
    pub(super) then: Option<FileState>,
    /// The file can only come back when others are deleted first: a file or a link
    /// that has the name of its folder, or those in a folder that has its name.
    pub(super) after_deletions: bool,
    #[serde(skip)]
    action: UndoAction,
}

#[cfg(all(test, unix))]
impl Step {
    pub(super) fn new(path: &str, now: Option<FileState>, then: Option<FileState>) -> Self {
        Self {
            path: path.into(),
            now,
            then,
            after_deletions: false,
            action: UndoAction::Restore,
        }
    }
}

impl FileState {
    pub(super) fn is_link(&self) -> bool {
        self.mode == LINK
    }
}

/// The calls that changed one file, oldest first.
#[derive(Default)]
struct Touched {
    changes: Vec<Change>,
    others: BTreeSet<Uuid>,
    unsure: Option<String>,
}

impl UndoStore {
    /// Decides what taking back `turns` of a chat will do to the project as it is
    /// now. The turns need not be the last ones.
    pub(super) async fn plan(&self, session: Uuid, turns: &[Uuid]) -> Result<Plan, Refusal> {
        // A call of these turns that is still missing then counts as unsure.
        self.settle_for(WAIT).await;
        let mut history = self.history(session).await?;
        history.retain(|(call, _)| turns.contains(&call.turn));
        let Some((first, _)) = history.first() else {
            let why = turns.iter().find_map(|turn| self.not_recorded(*turn));
            return Err(why.map_or(Refusal::NotRecorded, Refusal::Store));
        };
        let (root, prompt) = (first.record.folder.clone(), first.record.prompt.clone());
        if history.iter().any(|(call, _)| call.record.folder != root) {
            return Err(Refusal::SeveralFolders);
        }
        if look_in_time(&root).await?.is_none() {
            return Err(Refusal::FolderGone);
        }
        let folder = Arc::new(self.folder(&root).await?);
        if folder.root != root || folder.repository.path != first.repository.path {
            return Err(Refusal::FolderGone);
        }

        let snapshot = folder.copy().await?.snapshot;
        let repository = &folder.repository;
        let files = repository.files(&snapshot.tree).await?;
        let mut left_alone = left_out(&history);
        let mut stays = commits(&folder, &history).await;
        let mut touched = BTreeMap::<String, Touched>::new();
        for (call, changes) in &history {
            let unsure = why_unsure(call);
            if let Some(why) = unsure.as_ref().filter(|_| changes.is_empty()) {
                stays.push(format!("What one command changed is not known: {why}."));
            }
            for change in changes {
                let file = touched.entry(change.path.clone()).or_default();
                file.changes.push(change.clone());
                let others = call.record.shared.get(&change.path);
                file.others.extend(others.into_iter().flatten());
                file.unsure = file.unsure.take().or(unsure.clone());
            }
        }
        stays.push(
            "Files that Git ignores, files over 32 MiB, files with credentials, \
             repositories inside the project, databases, everything outside the project \
             and anything already sent stay as they are."
                .into(),
        );

        let missing = touched.keys().filter(|path| !files.contains_key(*path));
        let missing: Vec<_> = missing.cloned().collect();
        let at = root.clone();
        let places = read_about(&root, session, move || {
            let look = |path: String| (path.clone(), place(&at, &path));
            missing.into_iter().map(look).collect()
        });
        let mut places: HashMap<String, Place> = places.await?;

        let mut steps = Vec::new();
        for (path, file) in touched {
            let now = files.get(&path).cloned();
            let place = places.remove(&path).unwrap_or(Place::Free);
            let hidden = matches!(place, Place::Hidden);
            if now == file.changes[0].before && !hidden {
                continue;
            }
            let back = match file.unsure {
                _ if hidden => Err(NOT_COPIED.into()),
                _ if !file.others.is_empty() => Err(SHARED.into()),
                Some(why) => Err(why),
                None => take_back(repository, &now, file.changes).await?,
            };
            match back {
                Ok((then, _)) if then == now => {}
                Ok((then, action)) => steps.push((
                    Step {
                        path,
                        now,
                        then,
                        after_deletions: false,
                        action,
                    },
                    place,
                )),
                Err(reason) => left_alone.push(LeftAlone {
                    path,
                    reason,
                    chats: file.others.into_iter().collect(),
                }),
            }
        }
        let at = root.clone();
        let steps = read_about(&root, session, move || {
            let steps = make_room(&at, steps, &mut left_alone);
            (steps, left_alone)
        });
        let (steps, mut left_alone) = steps.await?;
        if steps.iter().any(|step| step.now.is_none()) {
            stays.push("Deleted files come back with the usual permissions.".into());
        }
        left_alone.sort_by(|a, b| a.path.cmp(&b.path));

        let mut turns: Vec<Uuid> = history.iter().map(|(call, _)| call.turn).collect();
        turns.dedup();
        let files = steps.iter().map(|step| PlannedFile {
            path: step.path.clone(),
            action: step.action,
        });
        let mut shown = UndoPlan {
            turns,
            folder: root.to_string_lossy().into_owned(),
            files: files.collect(),
            left_alone,
            stays,
            digest: String::new(),
            undo_turn_id: None,
        };
        let whole = serde_json::to_vec(&(session, &shown, &steps));
        let whole = whole.map_err(|error| UndoError::Failed(error.to_string()))?;
        shown.digest = format!("{:x}", Sha256::digest(whole));
        Ok(Plan {
            shown,
            steps,
            folder,
            prompt,
        })
    }
}

fn why_unsure(call: &RecordedCall) -> Option<String> {
    let open = || "the call has not ended".to_string();
    let unsure = call.record.unsure.clone();
    unsure.or_else(|| (!call.has_ended()).then(open))
}

/// What the calls wrote or deleted without a copy.
fn left_out(history: &[(RecordedCall, Vec<Change>)]) -> Vec<LeftAlone> {
    let left_out: BTreeMap<_, _> = history
        .iter()
        .flat_map(|(call, _)| &call.record.left_out)
        .collect();
    let left_out = left_out.into_iter().map(|(path, why)| LeftAlone {
        path: path.clone(),
        reason: match why {
            Why::Ignored => "Git ignores it, so Ocean has no copy",
            Why::TooLarge => "it is larger than 32 MiB, so Ocean has no copy",
            Why::Private => "it may hold credentials, so Ocean has no copy",
            Why::NestedRepository => "it is a repository of its own, so Ocean has no copy",
            Why::Unreadable => "Ocean could not read it",
        }
        .into(),
        chats: Vec::new(),
    });
    left_out.collect()
}

/// Says what stays of the project's branch.
async fn commits(folder: &Folder, history: &[(RecordedCall, Vec<Change>)]) -> Vec<String> {
    let (mut commits, mut moved) = (0, false);
    for (call, _) in history {
        let Record {
            head_before,
            head_after,
            ..
        } = &call.record;
        let Some(after) = head_after.as_ref().filter(|_| head_before != head_after) else {
            continue;
        };
        moved = true;
        let git = Git::project(&folder.repository.program, &folder.root);
        let count = git.args(["rev-list", "--count", after]);
        let count = count.args(head_before.as_ref().map(|before| format!("^{before}")));
        // A commit may be gone by now.
        let count = count.line().await.ok().and_then(|n| n.parse::<u64>().ok());
        commits += count.unwrap_or(0);
    }
    let stays = match commits {
        0 if moved => "The project stays on the commit that it was moved to.".into(),
        0 => return Vec::new(),
        1 => "1 commit stays.".into(),
        n => format!("{n} commits stay."),
    };
    vec![stays]
}

type Back = Result<(Option<FileState>, UndoAction), String>;

/// Takes `changes`, oldest first, back out of the file `now`, or says why that
/// cannot be done.
async fn take_back(
    repository: &Repository,
    now: &Option<FileState>,
    changes: Vec<Change>,
) -> Result<Back, UndoError> {
    // Changes that follow each other count as one. Between others somebody else
    // changed the file, and that stays.
    let mut joined = Vec::<Change>::new();
    for change in changes {
        match joined.last_mut() {
            Some(last) if last.after == change.before => last.after = change.after,
            _ => joined.push(change),
        }
    }
    joined.retain(|change| change.before != change.after);
    let (mut file, mut merged) = (now.clone(), false);
    for Change { before, after, .. } in joined.into_iter().rev() {
        if file == after {
            file = before;
        } else if file != before {
            let (Some(ours), Some(base), Some(theirs)) = (&file, &after, &before) else {
                return Ok(Err(REPLACED.into()));
            };
            match merge(repository, ours, base, theirs).await? {
                Ok(both) => file = Some(both),
                Err(why) => return Ok(Err(why.into())),
            }
            merged = true;
        }
    }
    let action = match file {
        None => UndoAction::Delete,
        Some(_) if merged => UndoAction::Merge,
        Some(_) => UndoAction::Restore,
    };
    Ok(Ok((file, action)))
}

/// Makes the change from `base` to `theirs` in `ours`.
async fn merge(
    repository: &Repository,
    ours: &FileState,
    base: &FileState,
    theirs: &FileState,
) -> Result<Result<FileState, &'static str>, UndoError> {
    let files = [ours, base, theirs];
    if files.iter().any(|file| file.is_link()) {
        return Ok(Err(REPLACED));
    }
    let id = if ours.id == base.id {
        theirs.id.clone()
    } else if base.id == theirs.id || ours.id == theirs.id {
        ours.id.clone()
    } else {
        let work = repository.scratch()?;
        let folder = work.path().join("files");
        repository
            .write_out(files.into_iter().enumerate(), &folder)
            .await?;
        for n in 0..files.len() {
            if std::fs::read(folder.join(n.to_string()))?.contains(&0) {
                return Ok(Err(NOT_TEXT));
            }
        }
        let git = repository.git_in(&folder, &folder.join("index"));
        let both = match git
            .args(["merge-file", "-p", "-q", "0", "1", "2"])
            .run()
            .await
        {
            Ok(both) => both.stdout,
            Err(UndoError::Failed(_)) => return Ok(Err(LATER)),
            Err(why) => return Err(why),
        };
        let git = repository.git().args(["hash-object", "-w", "--stdin"]);
        git.input(both).line().await?
    };
    let mode = match ours.mode == base.mode {
        true => theirs.mode.clone(),
        false => ours.mode.clone(),
    };
    Ok(Ok(FileState { mode, id }))
}

/// What is in the place of a file that the copy of the project does not have.
enum Place {
    Free,
    /// This link stands for one of its folders.
    BehindLink(String),
    /// This file has the name of one of its folders.
    BelowFile(String),
    /// A folder has its name.
    Folder,
    /// Something that is left out of the copy.
    Hidden,
}

fn place(root: &Path, path: &str) -> Place {
    for (end, _) in path.match_indices('/') {
        match root.join(&path[..end]).symlink_metadata() {
            Err(_) => return Place::Free,
            Ok(meta) if meta.is_symlink() => return Place::BehindLink(path[..end].into()),
            Ok(meta) if !meta.is_dir() => return Place::BelowFile(path[..end].into()),
            Ok(_) => {}
        }
    }
    match root.join(path).symlink_metadata() {
        Err(_) => Place::Free,
        Ok(meta) if meta.is_dir() => Place::Folder,
        Ok(_) => Place::Hidden,
    }
}

/// Keeps the steps for which there is room, once the files that the plan deletes
/// are gone.
fn make_room(root: &Path, steps: Vec<(Step, Place)>, left_alone: &mut Vec<LeftAlone>) -> Vec<Step> {
    let deleted = steps.iter().filter(|(step, _)| step.then.is_none());
    let deleted: HashSet<PathBuf> = deleted.map(|(step, _)| root.join(&step.path)).collect();
    let room = |(mut step, place): (Step, Place)| {
        let reason = match place {
            Place::Free => return Some(step),
            Place::BelowFile(path) | Place::BehindLink(path)
                if deleted.contains(&root.join(&path)) =>
            {
                None
            }
            Place::Folder if holds_only(&root.join(&step.path), &deleted) => None,
            Place::BehindLink(_) => Some(BEHIND_LINK),
            _ => Some(IN_THE_WAY),
        };
        let Some(reason) = reason else {
            step.after_deletions = true;
            return Some(step);
        };
        left_alone.push(LeftAlone {
            path: step.path,
            reason: reason.into(),
            chats: Vec::new(),
        });
        None
    };
    steps.into_iter().filter_map(room).collect()
}

/// Whether `folder` is gone when `files` are deleted.
fn holds_only(folder: &Path, files: &HashSet<PathBuf>) -> bool {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return false;
    };
    let mut entries = entries.peekable();
    entries.peek().is_some()
        && entries.all(|entry| {
            entry.is_ok_and(|entry| {
                let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
                let path = entry.path();
                files.contains(&path) || (is_folder && holds_only(&path, files))
            })
        })
}
