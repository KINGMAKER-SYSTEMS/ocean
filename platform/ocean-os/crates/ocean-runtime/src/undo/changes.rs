//! What each turn of a chat changed, for the person who looks for one to take back.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use ocean_agent_sdk::undo::{ChangedFile, FileChange, TurnChanges};
use uuid::Uuid;

use super::record::WAIT;
use super::{lock, Change, UndoError, UndoStore};

/// Older turns are not listed.
const TURNS_LISTED: usize = 100;

impl UndoStore {
    /// Why nothing that a chat does in `cwd` is recorded, if that is so.
    pub async fn off(&self, cwd: &Path) -> Option<UndoError> {
        let folder = match self.folder(cwd).await {
            Ok(folder) => folder,
            Err(why) => return Some(why),
        };
        let any = folder.repository.git().args(["for-each-ref", "--count=1"]);
        if folder.repository.path.exists() && any.run().await.is_err() {
            let why = "Ocean's record of this project cannot be read";
            return Some(UndoError::Failed(why.into()));
        }
        // While a copy is being made, nobody knows yet.
        let copies = folder.shared.copies.try_lock().ok()?;
        copies.too_large.as_ref().map(|(_, why)| why.clone())
    }

    /// The turns of a chat that changed something, or that could not be recorded,
    /// newest first.
    pub async fn turns(&self, session: Uuid) -> Result<Vec<TurnChanges>, UndoError> {
        self.settle_for(WAIT).await;
        let mut turns = Vec::<TurnChanges>::new();
        let mut places = HashMap::new();
        let mut place_of = |turns: &mut Vec<_>, turn_id, started_ms, prompt: String| {
            *places.entry(turn_id).or_insert_with(|| {
                turns.push(TurnChanges {
                    turn_id,
                    started_ms,
                    prompt,
                    files: Vec::new(),
                    undoes: Vec::new(),
                    taken_back: false,
                    unsure: None,
                    not_recorded: None,
                });
                turns.len() - 1
            })
        };
        let mut changes = Vec::<Vec<Change>>::new();
        for (call, changed) in self.history(session).await? {
            let ended = call.has_ended();
            let place = place_of(&mut turns, call.turn, call.n, call.record.prompt);
            changes.resize_with(turns.len(), Vec::new);
            changes[place].extend(changed);
            turns[place].undoes = call.record.undoes;
            if ended {
                turns[place].unsure = turns[place].unsure.take().or(call.record.unsure);
            }
        }
        for (turn, changes) in turns.iter_mut().zip(changes) {
            turn.files = net(changes);
        }
        let not_recorded = lock(&self.not_recorded).clone();
        for miss in not_recorded.into_iter().filter(|m| m.session == session) {
            let place = place_of(&mut turns, miss.turn, miss.at, miss.prompt);
            turns[place].not_recorded = Some(miss.why.to_string());
        }

        turns.sort_by_key(|turn| std::cmp::Reverse(turn.started_ms));
        // An undo that was itself taken back does not count.
        let mut taken_back = HashSet::new();
        for turn in &mut turns {
            turn.taken_back = taken_back.contains(&turn.turn_id);
            if !turn.taken_back {
                taken_back.extend(turn.undoes.iter().copied());
            }
        }
        turns.truncate(TURNS_LISTED);
        Ok(turns)
    }
}

/// What all `changes`, oldest first, come to for each file.
fn net(changes: Vec<Change>) -> Vec<ChangedFile> {
    let mut files = BTreeMap::new();
    for change in changes {
        let ends = files.entry(change.path);
        ends.or_insert((change.before, None)).1 = change.after;
    }
    let files = files.into_iter().filter_map(|(path, (before, after))| {
        let change = match (&before, &after) {
            _ if before == after => return None,
            (None, _) => FileChange::Created,
            (_, None) => FileChange::Deleted,
            _ => FileChange::Changed,
        };
        Some(ChangedFile { path, change })
    });
    files.collect()
}
