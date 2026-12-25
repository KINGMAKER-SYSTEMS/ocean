//! What one chat can use of all notes, and finding the right ones among them.

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    path::Component,
};

use uuid::Uuid;

use super::*;
use crate::lifecycle::validate_text;

mod lessons;
mod list;
pub use lessons::lessons_in;
pub use list::ListedNote;

const DAY: i64 = 24 * 60 * 60;
/// A note that nobody has used for so long may no longer be true.
const UNUSED: i64 = 180 * DAY;
/// So many words of a question count.
pub const MAX_WORDS: usize = 64;
/// A word is rare when no more notes than this have it.
const RARE: usize = 3;
/// So many of the notes that fit best are looked at closer.
const CANDIDATES: usize = 200;

/// The notes that one chat can use. New ones go to the first place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteReach {
    shelves: Vec<Shelf>,
    /// The chat stays on its owner's own computers.
    local_only: bool,
}

impl NoteReach {
    fn of(shelves: Vec<Shelf>) -> Self {
        Self {
            shelves,
            local_only: false,
        }
    }

    /// Whether the chat stays on its owner's own computers. What such a chat saves is
    /// for others like it, because a chat on a hosted model would send it there.
    pub fn for_local_chat(self, local_only: bool) -> Self {
        Self { local_only, ..self }
    }
}

/// Leaves out the notes for chats that stay on their owner's own computers, unless this
/// parameter says that the chat is one.
fn may_have(local_only: &str) -> String {
    format!("({local_only} OR json_extract(m.body, '$.local_only') IS NOT 1)")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Shelf {
    scope: SessionMemoryScope,
    owner: PrincipalId,
    /// The chat's place has left this project. It keeps the notes up to this number,
    /// and no later one.
    until: Option<u64>,
}

impl Shelf {
    fn all(scope: SessionMemoryScope) -> Self {
        let owner = match scope {
            SessionMemoryScope::Room(_) => ROOM_PARTITION_OWNER,
            _ => LOCAL_OWNER,
        };
        Self {
            scope,
            owner: PrincipalId::new(owner),
            until: None,
        }
    }

    fn is_personal(&self) -> bool {
        self.scope == SessionMemoryScope::Operator
    }

    fn partition(&self) -> Result<&str> {
        let partition = self.scope.partition_principal();
        partition.ok_or(MemoryError::Disabled)
    }

    fn until(&self) -> i64 {
        self.until.map_or(i64::MAX, |until| until as i64)
    }
}

/// The notes of one scope and no others.
impl From<SessionMemoryScope> for NoteReach {
    fn from(scope: SessionMemoryScope) -> Self {
        Self::of(vec![Shelf::all(scope)])
    }
}

/// What to look for.
#[derive(Debug, Default)]
pub struct NoteQuery<'a> {
    /// A note with any of them is found, and more of them count more. Without any,
    /// the newest notes are.
    pub words: &'a [String],
    pub limit: usize,
    /// Leave out what has only one of several words, and a common one.
    pub only_fitting: bool,
}

/// What a search finds before somebody has looked for the files that these notes name.
/// Their disk may not answer, so nobody may hold the store meanwhile: all chats use it.
#[derive(Debug)]
pub struct Candidates {
    /// The best first, and more than were asked for, because any of them can come last.
    notes: Vec<Candidate>,
    limit: usize,
}

#[derive(Debug)]
struct Candidate {
    note: FoundNote,
    files: Vec<String>,
    shelf: Shelf,
    used_at: i64,
}

impl Candidates {
    pub fn name_files(&self) -> bool {
        self.notes.iter().any(|found| !found.files.is_empty())
    }

    /// Which of the files that these notes name are gone, by their paths in the working
    /// copy of the chat. It asks for each once, and only while that matters: the best note
    /// first, until enough of them are not in doubt.
    pub fn gone(&self, is_gone: impl Fn(&str) -> bool) -> HashSet<String> {
        let mut known: HashMap<&String, bool> = HashMap::new();
        let mut open = self.limit;
        for found in &self.notes {
            if open == 0 {
                break;
            }
            let mut files = found.files.iter();
            let in_doubt = found.note.doubt.is_some()
                || files.any(|file| *known.entry(file).or_insert_with(|| is_gone(file)));
            open -= usize::from(!in_doubt);
        }
        let gone = known.into_iter().filter(|(_, is_gone)| *is_gone);
        gone.map(|(file, _)| file.clone()).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundNote {
    pub fact: RetainedFact,
    /// One of the operator's own, not of the chat's project or Room.
    pub personal: bool,
    /// The chat that wrote the text as it is, nil for the operator, and its client
    /// and commit.
    pub chat: Option<String>,
    pub client: Option<String>,
    pub commit: Option<String>,
    /// A lesson of a job whose work was merged, as that commit.
    pub merged: bool,
    /// Unix seconds.
    pub written_at: i64,
    pub doubt: Option<Doubt>,
}

/// Why a note may no longer be true.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Doubt {
    Unused,
    /// It names this file, which is gone.
    FileGone(String),
}

/// What became of a note to save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Retained {
    New(RetainedFact),
    /// This one says the same.
    Known(RetainedFact),
    /// This one has four fifths of the words, so it is the one to edit.
    Similar(RetainedFact),
}

/// How well a note fits, and where it is.
struct Hit<'a> {
    shelf: &'a Shelf,
    id: String,
    words: usize,
    rare: bool,
    rank: f64,
}

impl SqliteMemoryStore {
    /// What a chat in a project can use: the notes of the project, those that the chats
    /// of its place could use before, and the operator's own.
    ///
    /// `place` names the chats that always have the same project, also when that becomes
    /// another one: two places with one name would hand each other their notes. When it
    /// does, they keep the notes that they could use until then. These are not given to
    /// the other places of the project that they have come to.
    pub fn project_reach(&mut self, project: Uuid, place: Option<&str>) -> Result<NoteReach> {
        let mut shelves = vec![Shelf::all(SessionMemoryScope::for_project(project))];
        if let Some(place) = place {
            let is_home: bool = self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM memory_homes
                               WHERE place = ?1 AND project = ?2 AND until_seq IS NULL)",
                params![place, project],
                |row| row.get(0),
            )?;
            if !is_home {
                self.keep_reach(&[(NoteReach::of(Vec::new()), project, place)])?;
            }
            let mut earlier = self.conn.prepare(
                "SELECT project, until_seq FROM memory_homes
                 WHERE place = ?1 AND until_seq > 0 ORDER BY project",
            )?;
            let earlier = earlier.query_map([place], |row| {
                Ok(Shelf {
                    until: Some(row.get(1)?),
                    ..Shelf::all(SessionMemoryScope::for_project(row.get(0)?))
                })
            })?;
            for shelf in earlier {
                shelves.push(shelf?);
            }
        }
        shelves.push(Shelf::all(SessionMemoryScope::Operator));
        Ok(NoteReach::of(shelves))
    }

    /// Let a chat also use what an Ocean without places saved for these projects, and
    /// nothing that was saved for them since.
    pub fn add_older(&self, reach: &mut NoteReach, projects: &[Uuid]) -> Result<()> {
        let mut older = self
            .conn
            .prepare("SELECT until_seq FROM memories_before_places WHERE partition = ?1")?;
        for project in projects {
            let mut shelf = Shelf::all(SessionMemoryScope::for_project(*project));
            let until = older.query_row([shelf.partition()?], |row| row.get(0));
            let Some(until) = until.optional()? else {
                continue;
            };
            match reach.shelves.iter_mut().find(|it| it.scope == shelf.scope) {
                Some(kept) => kept.until = kept.until.map(|kept| kept.max(until)),
                None => {
                    shelf.until = Some(until);
                    reach.shelves.push(shelf);
                }
            }
        }
        Ok(())
    }

    /// The chats that could use each of these have that project and place now, and keep
    /// what they could use. All of them or none.
    pub fn keep_reach(&mut self, moved: &[(NoteReach, Uuid, &str)]) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (before, project, place) in moved {
            Self::move_in(&tx, place, *project, &before.shelves)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn move_in(tx: &Transaction<'_>, place: &str, project: Uuid, before: &[Shelf]) -> Result<()> {
        let left: Option<Uuid> = tx
            .query_row(
                "SELECT project FROM memory_homes WHERE place = ?1 AND until_seq IS NULL",
                [place],
                |row| row.get(0),
            )
            .optional()?;
        let left = left.map(|left| Shelf::all(SessionMemoryScope::for_project(left)));
        for shelf in before.iter().chain(&left) {
            let Some(earlier) = project_in(shelf.partition()?).filter(|it| *it != project) else {
                continue;
            };
            tx.execute(
                "INSERT INTO memory_homes (place, project, until_seq)
                 SELECT ?1, ?2, COALESCE(MAX(seq), 0) FROM memories
                 WHERE partition = ?3 AND owner = ?4 AND seq <= ?5 AND deleted_at IS NULL
                 ON CONFLICT (place, project) DO UPDATE SET
                     until_seq = max(excluded.until_seq, COALESCE(until_seq, 0))",
                params![
                    place,
                    earlier,
                    shelf.partition()?,
                    shelf.owner.0,
                    shelf.until()
                ],
            )?;
        }
        tx.execute(
            "INSERT INTO memory_homes (place, project) VALUES (?1, ?2)
             ON CONFLICT (place, project) DO UPDATE SET until_seq = NULL",
            params![place, project],
        )?;
        Ok(())
    }

    /// The notes that fit best: those with more of the words first, and of two with
    /// as many that of the project before the operator's own. [`Self::take_notes`] has
    /// the last word on them.
    pub fn find_notes(
        &self,
        reach: &NoteReach,
        query: &NoteQuery<'_>,
        now: i64,
    ) -> Result<Candidates> {
        let limit = clamp_page_limit(Some(query.limit));
        let mut hits = match query.words {
            [] => self.newest(reach, limit)?,
            words => self.with_words(reach, words)?,
        };
        if query.only_fitting {
            let enough = query.words.len().min(2);
            hits.retain(|hit| hit.words >= enough || hit.rare);
        }
        hits.sort_by(|a, b| {
            let order = |hit: &Hit<'_>| (Reverse(hit.words), hit.shelf.is_personal());
            order(a)
                .cmp(&order(b))
                .then_with(|| a.rank.total_cmp(&b.rank))
        });
        hits.truncate(CANDIDATES.max(limit));
        let mut notes = Vec::new();
        for hit in hits {
            notes.extend(self.look_at(&hit, now)?);
        }
        Ok(Candidates { notes, limit })
    }

    /// The best of these, which count as used now. One that may no longer be true comes
    /// after all others: one that names a file which is `gone`, or that nobody has used.
    pub fn take_notes(
        &self,
        found: &Candidates,
        gone: &HashSet<String>,
        now: i64,
    ) -> Result<Vec<FoundNote>> {
        let mut notes = Vec::new();
        for candidate in &found.notes {
            let file = candidate.files.iter().find(|file| gone.contains(*file));
            let doubt = file.cloned().map(Doubt::FileGone);
            notes.push((candidate, doubt.or_else(|| candidate.note.doubt.clone())));
        }
        notes.sort_by_key(|(_, doubt)| doubt.is_some());
        notes.truncate(found.limit);
        for (candidate, _) in &notes {
            let Candidate {
                note,
                shelf,
                used_at,
                ..
            } = candidate;
            // Once a day is enough, and a full disk must not stop the search.
            if now - used_at >= DAY {
                let _ = self.conn.execute(
                    "INSERT INTO memory_uses (partition, owner, id, used_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (partition, owner, id) DO UPDATE SET used_at = excluded.used_at",
                    params![shelf.partition()?, shelf.owner.0, note.fact.id.0, now],
                );
            }
        }
        let notes = notes.into_iter().map(|(candidate, doubt)| FoundNote {
            doubt,
            ..candidate.note.clone()
        });
        Ok(notes.collect())
    }

    fn newest<'a>(&self, reach: &'a NoteReach, limit: usize) -> Result<Vec<Hit<'a>>> {
        let mut rows = self.conn.prepare(&format!(
            "SELECT m.id, m.updated_at
             FROM memory_text t JOIN memories m USING (partition, owner, id)
             WHERE t.partition = ?1 AND t.owner = ?2 AND m.seq <= ?3 AND {}
             ORDER BY m.updated_at DESC, m.seq DESC LIMIT ?4",
            may_have("?5")
        ))?;
        let mut hits = Vec::new();
        for shelf in &reach.shelves {
            let key = params![
                shelf.partition()?,
                shelf.owner.0,
                shelf.until(),
                limit as i64,
                reach.local_only
            ];
            let rows = rows.query_map(key, |row| {
                Ok(Hit {
                    shelf,
                    id: row.get(0)?,
                    words: 0,
                    rare: false,
                    rank: -(row.get::<_, i64>(1)? as f64),
                })
            })?;
            for hit in rows {
                hits.push(hit?);
            }
        }
        Ok(hits)
    }

    fn with_words<'a>(&self, reach: &'a NoteReach, words: &[String]) -> Result<Vec<Hit<'a>>> {
        let mut rows = self.conn.prepare(&format!(
            "SELECT m.id, bm25(memory_text)
             FROM memory_text t JOIN memories m USING (partition, owner, id)
             WHERE memory_text MATCH ?1 AND t.partition = ?2 AND t.owner = ?3
                   AND m.seq <= ?4 AND {}",
            may_have("?5")
        ))?;
        let mut hits: HashMap<(usize, String), Hit<'a>> = HashMap::new();
        for word in words.iter().take(MAX_WORDS) {
            // In quotes nothing in it is an operator.
            let word = format!("\"{}\"", word.replace('"', " "));
            let mut found: Vec<((usize, String), f64)> = Vec::new();
            for (at, shelf) in reach.shelves.iter().enumerate() {
                let key = params![
                    word,
                    shelf.partition()?,
                    shelf.owner.0,
                    shelf.until(),
                    reach.local_only
                ];
                let rows = rows.query_map(key, |row| Ok(((at, row.get(0)?), row.get(1)?)))?;
                for row in rows {
                    found.push(row?);
                }
            }
            let rare = found.len() <= RARE;
            for ((at, id), rank) in found {
                let hit = hits.entry((at, id)).or_insert_with_key(|(at, id)| Hit {
                    shelf: &reach.shelves[*at],
                    id: id.clone(),
                    words: 0,
                    rare: false,
                    rank: 0.0,
                });
                hit.words += 1;
                hit.rare |= rare;
                hit.rank += rank;
            }
        }
        let mut hits: Vec<_> = hits.into_values().collect();
        hits.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(hits)
    }

    fn look_at(&self, hit: &Hit<'_>, now: i64) -> Result<Option<Candidate>> {
        let mut row = self.conn.prepare_cached(
            "SELECT m.id, COALESCE(c.revision, 1), m.kind, m.seq,
                    substr(json_extract(m.body, '$.text'), 1, ?5),
                    length(json_extract(m.body, '$.text')) > ?5,
                    json_extract(m.body, '$.client'), m.provenance,
                    COALESCE(c.session_id, json_extract(m.history, '$[0].by_session')),
                    m.updated_at, max(m.updated_at, COALESCE(u.used_at, 0)), m.trust = 'verified'
             FROM memories m LEFT JOIN memory_changes c USING (partition, owner, id)
                             LEFT JOIN memory_uses u USING (partition, owner, id)
             WHERE m.partition = ?1 AND m.owner = ?2 AND m.id = ?3
                   AND length(CAST(m.id AS BLOB)) <= ?4",
        )?;
        let key = params![
            hit.shelf.partition()?,
            hit.shelf.owner.0,
            hit.id,
            MAX_FACT_ID_BYTES as i64,
            MAX_FACT_CHARS as i64,
        ];
        let found = row.query_row(key, |row| {
            let provenance: String = row.get(7)?;
            let provenance: Option<Provenance> = serde_json::from_str(&provenance).ok();
            let note = FoundNote {
                fact: read_fact(row)?,
                personal: hit.shelf.is_personal(),
                client: row.get(6)?,
                commit: provenance
                    .as_ref()
                    .map(|from| from.commit_sha.clone())
                    .filter(|commit| !commit.is_empty()),
                merged: row.get(11)?,
                chat: row.get(8)?,
                written_at: row.get(9)?,
                doubt: None,
            };
            Ok((note, provenance, row.get(10)?))
        });
        let Some((mut note, provenance, used_at)) = found.optional()? else {
            return Ok(None);
        };
        note.doubt = (now - used_at > UNUSED).then_some(Doubt::Unused);
        // The chats of a Room, or of the operator, work in different folders.
        let in_project = matches!(hit.shelf.scope, SessionMemoryScope::Project(_));
        let from = provenance.filter(|_| in_project);
        let anchors = from.map_or_else(Vec::new, |from| from.anchors);
        let files = anchors.into_iter().filter_map(|anchor| anchor.file);
        Ok(Some(Candidate {
            note,
            files: files.filter(|file| is_in_folder(file)).collect(),
            shelf: hit.shelf.clone(),
            used_at,
        }))
    }

    /// Save a note, unless the chat can already use one that says it.
    pub fn retain_note(
        &mut self,
        reach: &NoteReach,
        personal: bool,
        text: &str,
        kind: MemoryKind,
        source: NoteSource,
        now: i64,
    ) -> Result<Retained> {
        let mut shelves = reach.shelves.iter();
        let (shelf, known_to) = match personal {
            true => {
                let shelf = shelves.find(|shelf| shelf.is_personal());
                let shelf = shelf.ok_or_else(|| {
                    MemoryError::BadInput("the operator's own notes are not in reach here".into())
                })?;
                (shelf, std::slice::from_ref(shelf))
            }
            false => (
                shelves.next().ok_or(MemoryError::Disabled)?,
                &*reach.shelves,
            ),
        };
        let text = validate_text(text)?;
        if let Some(known) = self.find_same(known_to, text, reach.local_only)? {
            return Ok(known);
        }
        let source = NoteSource {
            local_only: reach.local_only,
            ..source
        };
        let mut place = self.scoped(&shelf.scope, &shelf.owner)?;
        let fact = place.retain_fact(text, kind, source, now)?;
        Ok(Retained::New(fact))
    }

    fn find_same(
        &self,
        shelves: &[Shelf],
        text: &str,
        local_only: bool,
    ) -> Result<Option<Retained>> {
        let words = distinct_words(text);
        let mut similar = None;
        let mut rows = self.conn.prepare(&format!(
            "SELECT m.id, COALESCE(c.revision, 1), m.kind, m.seq, t.text, 0
             FROM memory_text t JOIN memories m USING (partition, owner, id)
                                LEFT JOIN memory_changes c USING (partition, owner, id)
             WHERE t.partition = ?1 AND t.owner = ?2 AND m.seq <= ?3 AND {}
             ORDER BY m.seq",
            may_have("?4")
        ))?;
        for shelf in shelves {
            let key = params![shelf.partition()?, shelf.owner.0, shelf.until(), local_only];
            for fact in rows.query_map(key, read_fact)? {
                let fact = fact?;
                if fact.text.split_whitespace().eq(text.split_whitespace()) {
                    return Ok(Some(Retained::Known(fact)));
                }
                if are_similar(&distinct_words(&fact.text), &words) {
                    similar.get_or_insert(fact);
                }
            }
        }
        Ok(similar.map(Retained::Similar))
    }

    /// Edit a note that the chat can use, wherever it is.
    pub fn edit_note(
        &mut self,
        reach: &NoteReach,
        id: &MemoryId,
        expected_revision: u64,
        edit: MemoryEdit<'_>,
        source: NoteSource,
        now: i64,
    ) -> Result<u64> {
        let source = NoteSource {
            local_only: reach.local_only,
            ..source
        };
        for shelf in &reach.shelves {
            let is_in_reach: bool = self.conn.query_row(
                &format!(
                    "SELECT EXISTS(SELECT 1 FROM memories m
                                   WHERE m.partition = ?1 AND m.owner = ?2 AND m.id = ?3
                                         AND m.seq <= ?4 AND {})",
                    may_have("?5")
                ),
                params![
                    shelf.partition()?,
                    shelf.owner.0,
                    id.0,
                    shelf.until(),
                    reach.local_only
                ],
                |row| row.get(0),
            )?;
            if !is_in_reach {
                continue;
            }
            let mut place = self.scoped(&shelf.scope, &shelf.owner)?;
            match place.edit_fact(id, expected_revision, edit, source.clone(), now) {
                Err(MemoryError::NotFound) => {}
                edited => return edited,
            }
        }
        Err(MemoryError::NotFound)
    }
}

/// `id, revision, kind, seq, text, truncated`, as every query here begins.
fn read_fact(row: &rusqlite::Row<'_>) -> rusqlite::Result<RetainedFact> {
    Ok(RetainedFact {
        id: MemoryId(row.get(0)?),
        revision: row.get(1)?,
        kind: read_kind(row)?,
        seq: row.get(3)?,
        text: row.get(4)?,
        truncated: row.get(5)?,
    })
}

fn read_kind(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryKind> {
    let kind: String = row.get(2)?;
    MemoryKind::parse(&kind).ok_or(rusqlite::Error::InvalidQuery)
}

/// Whether this can name a file by its path from the root of a working copy, with a
/// folder: a bare name can be anywhere below.
pub fn is_in_folder(file: &str) -> bool {
    let mut parts = Path::new(file).components();
    file.contains('/') && parts.all(|part| matches!(part, Component::Normal(_)))
}

/// Whether they share four fifths of their words.
fn are_similar(some: &HashSet<String>, others: &HashSet<String>) -> bool {
    let shared = some.intersection(others).count();
    shared > 0 && shared * 5 >= some.len().max(others.len()) * 4
}

/// The project whose notes these are, if they are one's.
fn project_in(partition: &str) -> Option<Uuid> {
    partition.strip_prefix(PROJECT_PARTITION)?.parse().ok()
}

fn distinct_words(text: &str) -> HashSet<String> {
    text.split(|char: char| !char.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests;
