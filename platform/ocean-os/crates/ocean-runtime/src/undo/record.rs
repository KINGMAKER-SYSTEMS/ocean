//! One recorded call: a copy before it, a copy after it, and whose change it was.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;
use tokio::sync::OnceCell;
use tokio::task::AbortHandle;
use uuid::Uuid;

use super::folder::{name_in, Copy, Folder, Shared};
use super::repository::Repository;
use super::{lock, Change, LeftOut, Snapshot, UndoError, UndoStore, Why};
use crate::types::{MutationSink, ToolSideEffect};

/// How long a tool waits for the copy before it.
pub(super) const WAIT: Duration = Duration::from_secs(30);

/// Tools that report each file they write through [`MutationSink`], and the undo.
const EDIT_TOOLS: [&str; 4] = ["write", "edit", "hashline_edit", UNDO];
/// Stands for a tool in the record of an undo. No tool can have this name.
pub(super) const UNDO: &str = "ocean undo";
/// A longer first line of a prompt is cut.
const PROMPT_CHARS: usize = 200;

/// What the store keeps about a call besides its two copies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub tool: String,
    /// The id of the tool call in the chat.
    pub call: String,
    /// The first line of what the person wrote in this turn.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prompt: String,
    /// The turns that this undo takes back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub undoes: Vec<Uuid>,
    /// The top of the project folder.
    pub folder: PathBuf,
    /// The project's current commit before and after the call.
    pub head_before: Option<String>,
    pub head_after: Option<String>,
    /// Files that other chats may have changed too while the call ran, and those
    /// chats.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shared: BTreeMap<String, BTreeSet<Uuid>>,
    /// What appeared, vanished or was written during the call but is in neither
    /// copy, so that it cannot come back.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub left_out: LeftOut,
    /// Why the copy after the call cannot be trusted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsure: Option<String>,
}

/// A call as the store has it.
#[derive(Debug, Clone)]
pub struct RecordedCall {
    pub session: Uuid,
    pub turn: Uuid,
    /// When the call began, in milliseconds since 1970. No two are the same.
    pub n: u64,
    pub record: Record,
    pub(super) start: String,
    /// `None` until the call has ended.
    pub(super) end: Option<String>,
    pub(super) repository: Repository,
}

impl RecordedCall {
    pub fn has_ended(&self) -> bool {
        self.end.is_some()
    }

    /// The files that this call changed.
    pub async fn changes(&self) -> Result<Vec<Change>, UndoError> {
        match &self.end {
            Some(end) => self.repository.diff(&self.start, end).await,
            None => Ok(Vec::new()),
        }
    }
}

/// Records the calls of one turn.
pub struct Recorder {
    store: Arc<UndoStore>,
    pub(super) session: Uuid,
    pub(super) turn: Uuid,
    cwd: PathBuf,
    pub(super) prompt: String,
    undoes: Vec<Uuid>,
    folder: OnceCell<Arc<Folder>>,
    /// Set when nothing in this turn can be recorded.
    off: AtomicBool,
    /// A copy that took longer than [`WAIT`].
    late: Mutex<Option<AbortHandle>>,
    /// Tells other chats that this one runs something without a record.
    unrecorded: Mutex<Option<StillRunning>>,
    /// Files that an edit tool reported during the running call.
    reported: Mutex<HashSet<String>>,
}

impl Recorder {
    pub(super) fn new(
        store: Arc<UndoStore>,
        session: Uuid,
        turn: Uuid,
        cwd: &Path,
        prompt: &str,
        undoes: Vec<Uuid>,
    ) -> Arc<Self> {
        let first_line = prompt.trim().lines().next().unwrap_or_default().trim_end();
        Arc::new(Self {
            store,
            session,
            turn,
            cwd: cwd.to_path_buf(),
            prompt: first_line.chars().take(PROMPT_CHARS).collect(),
            undoes,
            folder: OnceCell::new(),
            off: AtomicBool::new(false),
            late: Mutex::default(),
            unrecorded: Mutex::default(),
            reported: Mutex::default(),
        })
    }

    /// Copies the folder before `tool` runs. The call ends when the returned
    /// value is dropped, whether the tool finished, failed or was stopped.
    /// `None` when the call cannot be recorded; the tool runs either way.
    pub async fn before(self: &Arc<Self>, tool: &str, call: &str) -> Option<OpenCall> {
        if self.off.load(Ordering::Relaxed) {
            return None;
        }
        // An earlier call has ended by now.
        drop(lock(&self.unrecorded).take());
        match self.open(tool, call).await {
            Ok(open) => Some(open),
            Err(why) => {
                self.off.fetch_or(why.lasts(), Ordering::Relaxed);
                self.store.note(self, why);
                *lock(&self.unrecorded) = self.still_running();
                None
            }
        }
    }

    pub(super) async fn open(
        self: &Arc<Self>,
        tool: &str,
        call: &str,
    ) -> Result<OpenCall, UndoError> {
        if lock(&self.late)
            .as_ref()
            .is_some_and(|copy| !copy.is_finished())
        {
            return Err(UndoError::StillCopying);
        }
        let copy = tokio::spawn(self.clone().copy());
        let running = copy.abort_handle();
        let Ok(copied) = tokio::time::timeout(WAIT, copy).await else {
            // The copy goes on, so that a later call finds it done. When that one
            // has to wait as long, nothing in this turn waits again.
            let earlier = lock(&self.late).replace(running);
            self.off.store(earlier.is_some(), Ordering::Relaxed);
            return Err(UndoError::StillCopying);
        };
        let (folder, copy) = copied??;
        // Runs to its end when the turn is stopped meanwhile. Otherwise the store
        // could keep a call that never ends.
        let (tool, call) = (tool.to_string(), call.to_string());
        tokio::spawn(self.clone().begin(folder, copy, tool, call)).await?
    }

    async fn copy(self: Arc<Self>) -> Result<(Arc<Folder>, Copy), UndoError> {
        let open = || async { self.store.folder(&self.cwd).await.map(Arc::new) };
        let folder = self.folder.get_or_try_init(open).await?;
        folder.shared.wait_for_ended_calls().await;
        Ok((folder.clone(), folder.copy().await?))
    }

    async fn begin(
        self: Arc<Self>,
        folder: Arc<Folder>,
        copy: Copy,
        tool: String,
        call: String,
    ) -> Result<OpenCall, UndoError> {
        lock(&self.reported).clear();
        let n = self.store.next_number();
        let entry = Entry::add(
            &folder.shared,
            Running {
                n,
                session: self.session,
                edits: EDIT_TOOLS.contains(&tool.as_str()),
                before: Point::new(&copy),
                ..Running::default()
            },
        );
        let before = copy.snapshot;
        drop(copy.copies);
        let record = Record {
            tool,
            call,
            prompt: self.prompt.clone(),
            undoes: self.undoes.clone(),
            folder: folder.root.clone(),
            head_before: before.head.clone(),
            head_after: None,
            shared: BTreeMap::new(),
            left_out: LeftOut::new(),
            unsure: None,
        };
        let repository = &folder.repository;
        let start = repository.commit(&before.tree, None, &record).await?;
        let name = format!("refs/undo/{}/{}/{n}", self.session, self.turn);
        repository.set_ref(&name, Some(&start)).await?;
        Ok(OpenCall(Some(Opened {
            runtime: Handle::current(),
            recorder: self,
            folder,
            entry,
            before,
            start,
            name,
            record,
        })))
    }

    /// Tells other chats that something of this one still runs, for as long as the
    /// returned value lives. What it changes is not recorded, and they do not take it
    /// for theirs. `None` where nothing is recorded.
    pub(crate) fn still_running(&self) -> Option<StillRunning> {
        let folder = self.folder.get()?;
        let call = Running {
            n: self.store.next_number(),
            session: self.session,
            ..Running::default()
        };
        Some(StillRunning(Entry::add(&folder.shared, call)))
    }

    /// Names files that the running call wrote.
    pub(super) fn report(&self, files: impl IntoIterator<Item = String>) {
        lock(&self.reported).extend(files);
    }
}

#[async_trait]
impl MutationSink for Recorder {
    fn record(&self, mutation: &ToolSideEffect) {
        let ToolSideEffect::FileMutation { path, .. } = mutation else {
            return;
        };
        let Ok(path) = path.canonicalize() else {
            return;
        };
        let own = self.folder.get().map(|folder| &folder.root);
        self.report(own.and_then(|root| name_in(root, &path)));
        // Calls that run in another project folder must not take the file for theirs.
        // Those in this one learn it from the record, if there is one.
        let unrecorded = lock(&self.unrecorded).is_some();
        for (root, shared) in lock(&self.store.folders).iter() {
            let name = name_in(root, &path).filter(|_| unrecorded || own != Some(root));
            if let Some(name) = name {
                let edit = Running {
                    n: self.store.next_number(),
                    session: self.session,
                    named: HashSet::from([name]),
                    ..Running::default()
                };
                drop(Entry::add(shared, edit));
            }
        }
    }

    async fn drain(&self) -> Option<String> {
        None
    }
}

/// See [`Recorder::still_running`].
pub(crate) struct StillRunning(#[expect(dead_code, reason = "it is only held")] Entry);

/// A call that is being recorded. Dropping it ends the call: the copy after it
/// is made in the background, and the next call in this folder waits for that.
pub struct OpenCall(Option<Opened>);

struct Opened {
    /// The call may be dropped outside of it.
    runtime: Handle,
    recorder: Arc<Recorder>,
    folder: Arc<Folder>,
    entry: Entry,
    before: Snapshot,
    /// The commit that stands for the open call.
    start: String,
    /// The call's ref.
    name: String,
    record: Record,
}

impl OpenCall {
    /// Forgets a call that wrote nothing.
    pub(super) async fn discard(mut self) {
        let Some(call) = self.0.take() else { return };
        // A call that stays open is ended when Ocean starts again.
        let _ = call.folder.repository.set_ref(&call.name, None).await;
    }
}

impl Drop for OpenCall {
    fn drop(&mut self) {
        let Some(call) = self.0.take() else { return };
        let reported = std::mem::take(&mut *lock(&call.recorder.reported));
        call.entry.end();
        let (store, runtime) = (call.recorder.store.clone(), call.runtime.clone());
        store.ending.spawn_on(call.close(reported), &runtime);
    }
}

impl Opened {
    async fn close(mut self, reported: HashSet<String>) {
        let Err(why) = self.finish(reported).await else {
            return;
        };
        self.recorder.store.note(&self.recorder, why.clone());
        // The call stays in the store, but nobody can tell what it changed.
        self.record.unsure = Some(why.to_string());
        let _ = self.write(&self.before.tree).await;
    }

    async fn finish(&mut self, reported: HashSet<String>) -> Result<(), UndoError> {
        let repository = self.folder.repository.clone();
        let copy = self.folder.copy().await?;
        let changes = repository
            .diff(&self.before.tree, &copy.snapshot.tree)
            .await?;
        let reported = &self.folder.respell(reported, &changes);
        let (this, others) = self.entry.copied(Point::new(&copy), &changes, reported);
        let from_scratch = copy.copies.from_scratch > this.before.number;
        let after = copy.snapshot;
        drop(copy.copies);

        let mut suspects = Vec::new();
        for other in self.folder.shared.with_their_edits(others).await {
            let end = other.after.and_then(|copy| copy.tree);
            suspects.push(if !other.named.is_empty() {
                let named = self.folder.respell(other.named, &changes);
                Suspect::MayHaveEdited(other.session, named)
            } else if let Some(edits) = other.reported.filter(|_| other.edits) {
                Suspect::Edited(other.session, edits)
            } else {
                // Any change between the start of the later of the two calls and
                // the end of the earlier one may be from either.
                let later = other.before.number > this.before.number;
                let from = other.before.tree.filter(|_| later);
                let from = from.as_ref().unwrap_or(&self.before.tree);
                let to = end.as_ref().unwrap_or(&after.tree);
                let window = repository.diff(from, to).await?;
                let files = window.into_iter().map(|change| change.path).collect();
                match other.edits {
                    true => Suspect::MayHaveEdited(other.session, files),
                    false => Suspect::Ran(other.session, files),
                }
            });
        }
        let mut verdict = judge(&Evidence {
            changes: &changes,
            edits: this.edits,
            reported,
            before: &self.before.left_out,
            after: &after.left_out,
            from_scratch,
            suspects: &suspects,
        });
        // An edit tool has named the ones that it wrote.
        if !this.edits {
            verdict.left_out.extend(self.before.rewritten(&after));
        }

        let nothing = verdict.own.is_empty() && verdict.left_out.is_empty();
        if nothing && (this.edits || self.before.head == after.head) {
            return repository.set_ref(&self.name, None).await;
        }
        let tree = if verdict.own.len() == changes.len() {
            after.tree
        } else {
            repository
                .tree_with(&self.before.tree, &verdict.own)
                .await?
        };
        self.record.head_after = after.head;
        self.record.shared = verdict.shared;
        self.record.left_out = verdict.left_out;
        self.write(&tree).await
    }

    async fn write(&self, tree: &str) -> Result<(), UndoError> {
        let repository = &self.folder.repository;
        let end = repository
            .commit(tree, Some(&self.start), &self.record)
            .await?;
        repository.set_ref(&self.name, Some(&end)).await
    }
}

/// A call in one folder that runs, or that ended while another one still ran.
/// One without a record has no copies.
#[derive(Clone, Default)]
pub(super) struct Running {
    n: u64,
    session: Uuid,
    edits: bool,
    before: Point,
    ended: bool,
    after: Option<Point>,
    /// What an edit tool changed in the files that it named, known together with
    /// `after`. `None` when it named nothing.
    reported: Option<Vec<Change>>,
    /// The file here that an edit tool wrote whose chat works in another folder, or
    /// whose call has no record.
    named: HashSet<String>,
    /// The call has compared itself with the others.
    judged: bool,
}

/// A place in the order of copies, and the copy there if it is known.
#[derive(Clone, Default)]
struct Point {
    number: u64,
    tree: Option<String>,
}

impl Point {
    fn new(copy: &Copy) -> Self {
        Self {
            number: copy.number,
            tree: Some(copy.snapshot.tree.clone()),
        }
    }
}

impl Shared {
    /// Waits until the copy after every call that has ended by now is made.
    async fn wait_for_ended_calls(&self) {
        self.wait_for(|call| call.ended).await;
    }

    /// Returns the calls with these numbers, once it is known what the edit tools
    /// among them wrote. Those take only a moment.
    async fn with_their_edits(&self, numbers: Vec<u64>) -> Vec<Running> {
        let asked = |call: &&Running| numbers.contains(&call.n);
        self.wait_for(|call| call.edits && asked(&call)).await;
        lock(&self.calls).iter().filter(asked).cloned().collect()
    }

    /// Waits until the copy after each of `these` calls is made, or will not be made.
    async fn wait_for(&self, these: impl Fn(&Running) -> bool) {
        let waiting = |call: &&Running| call.after.is_none() && these(call);
        let numbers: Vec<u64> = lock(&self.calls)
            .iter()
            .filter(waiting)
            .map(|call| call.n)
            .collect();
        loop {
            let copied = self.copied.notified();
            if !lock(&self.calls)
                .iter()
                .filter(waiting)
                .any(|call| numbers.contains(&call.n))
            {
                return;
            }
            copied.await;
        }
    }
}

/// Keeps a call in the list of its folder.
struct Entry {
    shared: Arc<Shared>,
    n: u64,
}

impl Entry {
    fn add(shared: &Arc<Shared>, call: Running) -> Self {
        let n = call.n;
        lock(&shared.calls).push(call);
        Self {
            shared: shared.clone(),
            n,
        }
    }

    fn end(&self) {
        let mut calls = lock(&self.shared.calls);
        if let Some(call) = calls.iter_mut().find(|call| call.n == self.n) {
            call.ended = true;
        }
    }

    /// Notes the copy after this call. Returns the call, and the numbers of those of
    /// other chats that ran at some time while it did, oldest first.
    fn copied(
        &self,
        after: Point,
        changes: &[Change],
        reported: &HashSet<String>,
    ) -> (Running, Vec<u64>) {
        let mut calls = lock(&self.shared.calls);
        let place = calls.iter().position(|call| call.n == self.n);
        let this = &mut calls[place.expect("an entry stays until it is dropped")];
        this.after = Some(after);
        let named = changes
            .iter()
            .filter(|change| reported.contains(&change.path));
        this.reported = (!reported.is_empty()).then(|| named.cloned().collect());
        let this = this.clone();
        let others = calls.iter().filter(|call| {
            let over = |end: &Point| end.number < this.before.number;
            call.session != this.session && !call.after.as_ref().is_some_and(over)
        });
        let others = others.map(|call| call.n).collect();
        drop(calls);
        self.shared.copied.notify_waiters();
        (this, others)
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        let mut calls = lock(&self.shared.calls);
        let newest = self.shared.newest.load(Ordering::SeqCst);
        if let Some(call) = calls.iter_mut().find(|call| call.n == self.n) {
            // Without a copy after it, even the newest one may miss its changes.
            call.after.get_or_insert(Point {
                number: newest,
                tree: None,
            });
            call.judged = true;
        }
        // An ended call matters only to recorded ones that ran at the same time, or
        // whose first copy was already being made.
        let open = calls.iter().filter(|call| !call.judged);
        let recorded = open.filter(|call| call.before.tree.is_some());
        let oldest = recorded.map(|call| call.before.number).min();
        let oldest = oldest.unwrap_or(newest);
        calls.retain(|call| call.after.as_ref().is_none_or(|end| end.number >= oldest));
        drop(calls);
        self.shared.copied.notify_waiters();
    }
}

/// A call of another chat that ran at the same time.
enum Suspect {
    /// An edit tool, and what it changed in the files that it named.
    Edited(Uuid, Vec<Change>),
    /// An edit tool without such a record, and the files that it may have written.
    MayHaveEdited(Uuid, HashSet<String>),
    /// Anything else, and the files that changed while both calls ran.
    Ran(Uuid, HashSet<String>),
}

struct Evidence<'a> {
    /// Every file that differs between the copies before and after the call.
    changes: &'a [Change],
    /// The call was made by an edit tool, which `reported` these files.
    edits: bool,
    reported: &'a HashSet<String>,
    /// What the two copies leave out.
    before: &'a LeftOut,
    after: &'a LeftOut,
    /// The folder's index was made anew during the call.
    from_scratch: bool,
    suspects: &'a [Suspect],
}

#[derive(Default)]
struct Verdict {
    own: Vec<Change>,
    shared: BTreeMap<String, BTreeSet<Uuid>>,
    left_out: LeftOut,
}

/// Why `path`, or a folder around it, is left out.
fn hidden(left_out: &LeftOut, path: &str) -> Option<Why> {
    let mut folders = path.match_indices('/').map(|(end, _)| &path[..=end]);
    let around = || folders.find_map(|folder| left_out.get(folder));
    left_out.get(path).or_else(around).copied()
}

/// Decides which of the changes during a call are its own.
fn judge(evidence: &Evidence<'_>) -> Verdict {
    let Evidence { before, after, .. } = *evidence;
    let mut verdict = Verdict::default();
    for change in evidence.changes {
        let path = &change.path;
        // A file that only one of the copies could see was neither created nor
        // deleted. Taking that back would destroy it.
        let unseen = match (&change.before, &change.after) {
            (None, _) => hidden(before, path),
            (_, None) if evidence.from_scratch => hidden(after, path),
            (_, None) => after.get(path).copied(),
            _ => None,
        };
        if let Some(why) = unseen {
            verdict.left_out.insert(path.clone(), why);
            continue;
        }
        let reported = evidence.reported.contains(path);
        // An edit tool names every file that it wrote, unless it failed.
        let silent = evidence.edits && !reported;
        if silent && !evidence.reported.is_empty() {
            continue;
        }
        let others = match others(change, reported, evidence.suspects) {
            Others::Did => continue,
            Others::May(chats) => chats,
        };
        if !others.is_empty() {
            if silent {
                continue;
            }
            verdict.shared.insert(path.clone(), others);
        }
        verdict.own.push(change.clone());
    }
    if evidence.edits {
        // The tool wrote these, but no copy has them.
        for path in evidence.reported {
            let copied = evidence.changes.iter().any(|change| change.path == *path);
            if let Some(why) = hidden(after, path).filter(|_| !copied) {
                verdict.left_out.insert(path.clone(), why);
            }
        }
    } else {
        let only_in = |these: &LeftOut, those: &LeftOut| {
            let mut only = these.clone();
            only.retain(|path, _| !those.contains_key(path));
            only
        };
        verdict.left_out.extend(only_in(before, after));
        verdict.left_out.extend(only_in(after, before));
    }
    verdict
}

enum Others {
    /// Edits of other chats explain the change completely.
    Did,
    /// These chats may have made it, or a part of it.
    May(BTreeSet<Uuid>),
}

/// Who else may have made `change`. When the call `reported` the file, commands do
/// not count, or every edit during a long build would be shared.
fn others(change: &Change, reported: bool, suspects: &[Suspect]) -> Others {
    let mut chats = BTreeSet::new();
    let mut edited = false;
    let mut state = &change.before;
    for suspect in suspects {
        match suspect {
            Suspect::Edited(chat, edits) => {
                let edits = edits.iter().filter(|edit| edit.path == change.path);
                for edit in edits {
                    edited = true;
                    chats.insert(*chat);
                    if edit.before == *state {
                        state = &edit.after;
                    }
                }
            }
            Suspect::Ran(..) if reported => {}
            Suspect::MayHaveEdited(chat, files) | Suspect::Ran(chat, files) => {
                if files.contains(&change.path) {
                    chats.insert(*chat);
                }
            }
        }
    }
    if edited && !reported && *state == change.after {
        Others::Did
    } else {
        Others::May(chats)
    }
}

#[cfg(test)]
mod tests {
    use super::super::FileState;
    use super::*;

    fn change(path: &str, before: &str, after: &str) -> Change {
        let state = |id: &str| {
            (!id.is_empty()).then(|| FileState {
                mode: "100644".into(),
                id: id.into(),
            })
        };
        Change {
            path: path.into(),
            before: state(before),
            after: state(after),
        }
    }

    /// `a.txt` went from 1 to 3 during a call. Returns the chats that share the
    /// change with it, or `None` when the change is not the call's.
    fn sharers(edits: bool, reported: &[&str], suspects: &[Suspect]) -> Option<Vec<u128>> {
        let verdict = judge(&Evidence {
            changes: &[change("a.txt", "1", "3")],
            edits,
            reported: &reported.iter().map(|path| path.to_string()).collect(),
            before: &LeftOut::new(),
            after: &LeftOut::new(),
            from_scratch: false,
            suspects,
        });
        verdict.own.first()?;
        let chats = verdict.shared.into_values().flatten();
        Some(chats.map(|chat| chat.as_u128()).collect())
    }

    #[test]
    fn a_change_belongs_to_the_calls_that_can_have_made_it() {
        let edited = |chat, before, after| {
            let edit = change("a.txt", before, after);
            Suspect::Edited(Uuid::from_u128(chat), vec![edit])
        };
        let files = |path: &str| HashSet::from([path.to_string()]);
        let ran = |chat, path| Suspect::Ran(Uuid::from_u128(chat), files(path));
        let silent = |chat, path| Suspect::MayHaveEdited(Uuid::from_u128(chat), files(path));
        let alone = || Some(vec![]);
        let with = |chats: &[u128]| Some(chats.to_vec());
        for (suspects, command, silent_edit, edit) in [
            (vec![], alone(), alone(), alone()),
            (vec![ran(7, "b.txt")], alone(), alone(), alone()),
            (vec![silent(7, "b.txt")], alone(), alone(), alone()),
            // Edits of other chats explain all of it, or only a part.
            (vec![edited(7, "1", "3")], None, None, with(&[7])),
            (
                vec![edited(7, "1", "2"), edited(8, "2", "3")],
                None,
                None,
                with(&[7, 8]),
            ),
            (
                vec![edited(7, "1", "3"), ran(8, "a.txt")],
                None,
                None,
                with(&[7]),
            ),
            (vec![edited(7, "1", "2")], with(&[7]), None, with(&[7])),
            (vec![edited(7, "2", "3")], with(&[7]), None, with(&[7])),
            // Commands do not say what they wrote, nor do edits that failed.
            (
                vec![ran(7, "a.txt"), ran(8, "a.txt")],
                with(&[7, 8]),
                None,
                alone(),
            ),
            (vec![silent(7, "a.txt")], with(&[7]), None, with(&[7])),
        ] {
            assert_eq!(sharers(false, &[], &suspects), command);
            assert_eq!(sharers(true, &[], &suspects), silent_edit);
            assert_eq!(sharers(true, &["a.txt"], &suspects), edit);
            assert_eq!(sharers(true, &["b.txt"], &suspects), None);
        }
    }

    #[test]
    fn a_file_that_one_copy_could_not_see_is_neither_new_nor_gone() {
        let new = || change("gen/a.txt", "", "1");
        let gone = || change("gen/a.txt", "1", "");
        for (change, before, after, from_scratch, own) in [
            (new(), "", "", false, true),
            (new(), "gen/", "", false, false),
            (new(), "gen/a.txt", "", false, false),
            (gone(), "", "", true, true),
            (gone(), "", "gen/a.txt", false, false),
            // An index knows its files even in a folder that is ignored now.
            (gone(), "", "gen/", false, true),
            (gone(), "", "gen/", true, false),
        ] {
            let left_out = |path: &str| {
                let path = Some(path).filter(|path| !path.is_empty());
                let path = path
                    .into_iter()
                    .map(|path| (path.to_string(), Why::Ignored));
                path.collect::<LeftOut>()
            };
            let verdict = judge(&Evidence {
                changes: std::slice::from_ref(&change),
                edits: false,
                reported: &HashSet::new(),
                before: &left_out(before),
                after: &left_out(after),
                from_scratch,
                suspects: &[],
            });
            let named = verdict.left_out.contains_key(&change.path);
            assert_eq!((verdict.own == [change], !named), (own, own));
        }
    }
}
