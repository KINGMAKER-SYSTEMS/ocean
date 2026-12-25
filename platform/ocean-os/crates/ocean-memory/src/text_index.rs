//! The words of the notes, for a search. Triggers keep them, so that an older
//! Ocean, which knows nothing of this table, keeps them too.

use rusqlite::{Connection, Transaction};

use crate::Result;

/// The text of a row, or NULL when it holds something else.
const TEXT: &str = "CASE WHEN json_valid(body) AND json_type(body, '$.text') = 'text' \
                    THEN json_extract(body, '$.text') END";
const PARTS: [&str; 4] = [
    "memory_text",
    "memory_text_added",
    "memory_text_changed",
    "memory_text_removed",
];

/// Whoever changed the table `memories` itself has removed its triggers. Then all
/// of this is made again, from the rows.
pub(crate) fn keep(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let found: usize = tx.query_row(
        "SELECT count(*) FROM sqlite_master WHERE name IN (?1, ?2, ?3, ?4)",
        PARTS,
        |row| row.get(0),
    )?;
    if found < PARTS.len() {
        drop_from(&tx)?;
        // `rowid` cannot tie the two tables: SQLite may number the rows of
        // `memories` anew.
        let added = format!(
            "INSERT INTO memory_text (text, partition, owner, id)
             SELECT {TEXT}, partition, owner, id FROM memories
             WHERE deleted_at IS NULL AND {TEXT} IS NOT NULL"
        );
        let new = "AND partition = new.partition AND owner = new.owner AND id = new.id";
        let removed = "DELETE FROM memory_text
                       WHERE partition = old.partition AND owner = old.owner AND id = old.id";
        tx.execute_batch(&format!(
            "CREATE VIRTUAL TABLE memory_text USING fts5(
                 text, partition UNINDEXED, owner UNINDEXED, id UNINDEXED,
                 tokenize = 'porter unicode61 remove_diacritics 2');
             -- A forgotten note leaves no word behind.
             INSERT INTO memory_text (memory_text, rank) VALUES ('secure-delete', 1);
             {added};
             CREATE TRIGGER memory_text_added AFTER INSERT ON memories
                 BEGIN {added} {new}; END;
             CREATE TRIGGER memory_text_changed
                 AFTER UPDATE OF body, deleted_at, partition, owner, id ON memories
                 BEGIN {removed}; {added} {new}; END;
             CREATE TRIGGER memory_text_removed AFTER DELETE ON memories
                 BEGIN {removed}; END;"
        ))?;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn drop_from(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "DROP TRIGGER IF EXISTS memory_text_added;
         DROP TRIGGER IF EXISTS memory_text_changed;
         DROP TRIGGER IF EXISTS memory_text_removed;
         DROP TABLE IF EXISTS memory_text;",
    )?;
    Ok(())
}
