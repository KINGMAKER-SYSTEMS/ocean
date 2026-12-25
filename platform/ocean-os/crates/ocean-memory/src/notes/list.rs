//! The notes as their owner sees them: all but those of the Rooms, to look through
//! and to forget.

use super::*;

/// One line of the operator's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedNote {
    pub id: MemoryId,
    pub revision: u64,
    /// None for one of the operator's own.
    pub project: Option<Uuid>,
    pub kind: MemoryKind,
    pub text: String,
    pub updated_at: i64,
    /// Told only to chats that stay on their owner's own computers.
    pub local_only: bool,
}

impl SqliteMemoryStore {
    /// The operator's own notes and those of all projects. Each has at least one of
    /// `words`, which are in lower case, in any form or as a part of a longer word:
    /// somebody may still be typing. Those with more of them come first, then the
    /// newest. Without words these are the newest notes.
    pub fn list_notes(&self, words: &[String], limit: usize) -> Result<Vec<ListedNote>> {
        self.listed(words, None, clamp_page_limit(Some(limit)))
    }

    /// One note of that list.
    pub fn listed_note(&self, id: &MemoryId) -> Result<Option<ListedNote>> {
        Ok(self.listed(&[], Some(id), 1)?.pop())
    }

    /// The operator forgets a note of that list, as it was at this revision.
    pub fn forget_listed(&mut self, id: &MemoryId, revision: u64, now: i64) -> Result<()> {
        let note = self.listed_note(id)?.ok_or(MemoryError::NotFound)?;
        let shelf = Shelf::all(match note.project {
            Some(project) => SessionMemoryScope::for_project(project),
            None => SessionMemoryScope::Operator,
        });
        self.scoped(&shelf.scope, &shelf.owner)?.edit_fact(
            id,
            revision,
            MemoryEdit::Forget,
            Uuid::nil(),
            now,
        )?;
        Ok(())
    }

    fn listed(
        &self,
        words: &[String],
        id: Option<&MemoryId>,
        limit: usize,
    ) -> Result<Vec<ListedNote>> {
        let words = &words[..words.len().min(MAX_WORDS)];
        let mut rows = self.conn.prepare(
            "WITH found AS (
                 SELECT t.partition, t.owner, t.id, w.key
                 FROM json_each(?7) w CROSS JOIN memory_text t
                 WHERE memory_text MATCH '\"' || replace(w.value, '\"', ' ') || '\"'
                 UNION
                 SELECT t.partition, t.owner, t.id, w.key
                 FROM json_each(?7) w CROSS JOIN memory_text t
                 WHERE instr(lower(t.text), w.value)
             ), counted AS (
                 SELECT partition, owner, id, count(*) AS words
                 FROM found GROUP BY partition, owner, id
             )
             SELECT m.id, COALESCE(c.revision, 1), m.kind, substr(t.text, 1, ?5),
                    m.updated_at, m.partition, json_extract(m.body, '$.local_only') IS 1
             FROM memory_text t JOIN memories m USING (partition, owner, id)
                                LEFT JOIN memory_changes c USING (partition, owner, id)
                                LEFT JOIN counted n USING (partition, owner, id)
             WHERE t.owner = ?1 AND (t.partition = ?2 OR substr(t.partition, 1, length(?3)) = ?3)
                   AND length(CAST(m.id AS BLOB)) <= ?4
                   AND (?7 = '[]' OR n.words > 0) AND (?8 IS NULL OR t.id = ?8)
             ORDER BY n.words DESC, m.updated_at DESC, m.seq DESC LIMIT ?6",
        )?;
        let key = params![
            LOCAL_OWNER,
            OPERATOR_PARTITION,
            PROJECT_PARTITION,
            MAX_FACT_ID_BYTES as i64,
            MAX_FACT_CHARS as i64,
            limit as i64,
            serde_json::to_string(words)?,
            id.map(|id| &id.0),
        ];
        let rows = rows.query_map(key, |row| {
            let partition: String = row.get(5)?;
            Ok(ListedNote {
                id: MemoryId(row.get(0)?),
                revision: row.get(1)?,
                project: project_in(&partition),
                kind: read_kind(row)?,
                text: row.get(3)?,
                updated_at: row.get(4)?,
                local_only: row.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}
