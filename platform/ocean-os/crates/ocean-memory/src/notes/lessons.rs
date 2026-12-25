//! What a job learned. No chat is told a lesson before the job's work was merged.
//!
//! A lesson is a note of the job's project whose history begins with [`LESSON`] and
//! the job's chat. Until the merge its row says that it is deleted, so that no search
//! finds it, not even that of an older Ocean. Once somebody has edited or forgotten a
//! lesson, it is theirs, and what becomes of the work no longer changes it.

use super::*;

const LESSON: &str = "lesson";
/// So many lessons one message can have.
const MAX_LESSONS: usize = 3;

/// The lessons of the chat ?1, of the owner ?2, that nobody has changed.
const ITS_LESSONS: &str = "m.owner = ?2
     AND json_extract(m.history, '$[0].event') = 'lesson'
     AND json_extract(m.history, '$[0].by_session') = ?1
     AND NOT EXISTS (SELECT 1 FROM memory_changes c
                     WHERE c.partition = m.partition AND c.owner = m.owner AND c.id = m.id)";

impl SqliteMemoryStore {
    /// Keep the lessons in the last message of a job for [`Self::settle_lessons`]. They
    /// take the place of those that wait from an earlier message of its chat. A job
    /// without a project keeps none, because they would count in every project.
    pub fn keep_lessons(
        &mut self,
        reach: &NoteReach,
        message: &str,
        source: &NoteSource,
        files: impl Fn(&str) -> Vec<String>,
        now: i64,
    ) -> Result<()> {
        let project = |shelf: &&Shelf| matches!(shelf.scope, SessionMemoryScope::Project(_));
        let Some(shelf) = reach.0.first().filter(project) else {
            return Ok(());
        };
        let mut lessons = lessons_in(message).peekable();
        if lessons.peek().is_none() {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            &format!("DELETE FROM memories AS m WHERE trust = 'asserted' AND {ITS_LESSONS}"),
            params![source.session.to_string(), LOCAL_OWNER],
        )?;
        for text in lessons {
            let source = NoteSource {
                files: files(text),
                ..source.clone()
            };
            let mut note = source.note(shelf.owner.clone(), text, MemoryKind::Fact, LESSON, now);
            insert(&tx, shelf.partition()?, &mut note, Some(now))?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The work of a job was merged, or it was dropped or taken back. Merged, its
    /// lessons are notes like others from now on, unless a chat of the project can
    /// already use one that says the same. Otherwise nobody finds them, or no longer.
    /// The last word counts, and the same word again changes nothing. Returns how many
    /// lessons chats can use now.
    pub fn settle_lessons(
        &mut self,
        session: Uuid,
        merged: bool,
        url: Option<&str>,
        commit: Option<&str>,
        now: i64,
    ) -> Result<usize> {
        let session = session.to_string();
        if !merged {
            self.conn.execute(
                &format!(
                    "UPDATE memories AS m
                     SET trust = 'stale', deleted_at = COALESCE(deleted_at, ?3)
                     WHERE {ITS_LESSONS}"
                ),
                params![session, LOCAL_OWNER, now],
            )?;
            return Ok(0);
        }
        let mut lessons = self.conn.prepare(&format!(
            "SELECT m.partition, m.id, json_extract(m.body, '$.text'), m.provenance,
                    m.deleted_at IS NULL
             FROM memories m WHERE {ITS_LESSONS} ORDER BY m.seq"
        ))?;
        let lessons = lessons.query_map([&*session, LOCAL_OWNER], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })?;
        let lessons: Vec<(String, String, String, String, bool)> =
            lessons.collect::<rusqlite::Result<_>>()?;
        let mut usable = 0;
        for (partition, id, text, provenance, found) in lessons {
            if found {
                usable += 1;
                continue;
            }
            let project = partition.strip_prefix(PROJECT_PARTITION);
            let Some(project) = project.and_then(|id| id.parse().ok()) else {
                continue;
            };
            let shelves = [
                SessionMemoryScope::for_project(project),
                SessionMemoryScope::Operator,
            ];
            let is_new = self.find_same(&shelves.map(Shelf::all), &text)?.is_none();
            let mut provenance: Provenance = serde_json::from_str(&provenance)?;
            provenance.commit_sha = commit.unwrap_or_default().to_owned();
            provenance.tickets = url.into_iter().map(str::to_owned).collect();
            self.conn.execute(
                "UPDATE memories
                 SET trust = 'verified', provenance = ?4, updated_at = ?5,
                     deleted_at = CASE WHEN ?6 THEN NULL ELSE deleted_at END
                 WHERE partition = ?1 AND owner = ?2 AND id = ?3",
                params![
                    partition,
                    LOCAL_OWNER,
                    id,
                    serde_json::to_string(&provenance)?,
                    now,
                    is_new,
                ],
            )?;
            usable += usize::from(is_new);
        }
        Ok(usable)
    }
}

/// The lines of a message that begin with `lesson:`, without that, whether they are
/// in a list, quoted or bold. One that no note may hold is left out.
fn lessons_in(message: &str) -> impl Iterator<Item = &str> {
    const MARK: &str = "lesson:";
    let lessons = message.lines().filter_map(|line| {
        let line = line.trim_start_matches(['-', '*', '>', ' ', '\t']);
        let (mark, text) = line.split_at_checked(MARK.len())?;
        if !mark.eq_ignore_ascii_case(MARK) {
            return None;
        }
        let text = text.trim();
        let text = text.strip_prefix("**").unwrap_or(text);
        validate_text(text.strip_suffix("**").unwrap_or(text)).ok()
    });
    lessons.take(MAX_LESSONS)
}
