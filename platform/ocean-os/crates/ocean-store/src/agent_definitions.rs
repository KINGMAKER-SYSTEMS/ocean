//! What the approved definition of a room agent consisted of, and what happens to
//! the approval of an agent outside of a decision about that agent.
//!
//! A binding keeps the digest of the folder that was approved. The digest says
//! that the folder changed, not what changed in it, so this table keeps the names
//! of the files behind a digest and a hash of each. It never holds their words.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use ocean_core::RoomKey;
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};

use super::{
    write_u64_text, AgentBindingStatus, Result, RoomAgentAuthorityAudit, RoomAgentBinding,
    RoomStoreError, SqliteRoomStore,
};

pub(super) const AGENT_DEFINITIONS_DDL: &str = "
CREATE TABLE IF NOT EXISTS agent_definitions (
    digest TEXT PRIMARY KEY,
    files  TEXT NOT NULL   -- JSON object: path in the folder -> SHA-256
);";

const BINDING_COLUMNS: &str = "b.agent_member_id, b.agent_package_id, b.agent_definition_digest,
    b.agent_definition_revision, b.display_name, b.owner_member_id, b.authorized_by,
    b.authorized_at, b.activation_policy, b.context_policy, b.memory_scope,
    b.requested_capabilities, b.room_capability_grants, b.status, b.generation,
    b.decision_id, b.request_digest, b.revoked_at, b.revoked_by";

/// One room that an agent was approved in.
#[derive(Debug, Clone)]
pub struct RoomOfAgent {
    pub name: String,
    pub open: bool,
    pub binding: RoomAgentBinding,
}

impl SqliteRoomStore {
    /// Keep the files behind `digest`, and forget those that no approval names.
    pub fn remember_agent_definition(
        &mut self,
        digest: &str,
        files: &BTreeMap<String, String>,
    ) -> Result<()> {
        let files =
            serde_json::to_string(files).map_err(|e| RoomStoreError::Encode(e.to_string()))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let new = tx.execute(
            "INSERT OR IGNORE INTO agent_definitions (digest, files) VALUES (?1, ?2)",
            params![digest, files],
        )?;
        if new > 0 {
            tx.execute(
                "DELETE FROM agent_definitions WHERE digest <> ?1
                    AND digest NOT IN (SELECT agent_definition_digest FROM room_agent_bindings)",
                params![digest],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The files behind `digest`. None for an approval from before they were kept.
    pub fn agent_definition_files(&self, digest: &str) -> Result<Option<BTreeMap<String, String>>> {
        self.conn
            .query_row(
                "SELECT files FROM agent_definitions WHERE digest = ?1",
                params![digest],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|files| {
                serde_json::from_str(&files).map_err(|e| RoomStoreError::Encode(e.to_string()))
            })
            .transpose()
    }

    /// Every room that this agent folder was approved in, the closed ones too, the
    /// most recently used first.
    pub fn rooms_of_agent_package(&self, package_id: &str) -> Result<Vec<RoomOfAgent>> {
        let mut statement = self.conn.prepare(&format!(
            "SELECT {BINDING_COLUMNS}, r.id, r.name, r.closed_at IS NULL
               FROM room_agent_bindings b JOIN rooms r ON r.id = b.room_id
              WHERE b.agent_package_id = ?1
              ORDER BY r.updated_at DESC, r.id, b.agent_member_id"
        ))?;
        let rows = statement.query_map(params![package_id], |row| {
            let key = RoomKey::new(row.get::<_, String>(19)?);
            let binding = Self::binding_from_row(&key, row)?;
            Ok((binding, row.get(20)?, row.get(21)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (binding, name, open) = row?;
            out.push(RoomOfAgent {
                name,
                open,
                binding: binding?,
            });
        }
        Ok(out)
    }

    /// Suspend every active agent of a room that is being closed, each with its
    /// own line in the ledger. `actor` is who closes the room.
    pub(super) fn suspend_agents_on(
        tx: &Transaction<'_>,
        key: &RoomKey,
        actor: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let active = tx
            .prepare(&format!(
                "SELECT {BINDING_COLUMNS} FROM room_agent_bindings b
                  WHERE b.room_id = ?1 AND b.status = 'active' ORDER BY b.agent_member_id"
            ))?
            .query_map(params![key.as_str()], |row| {
                Self::binding_from_row(key, row)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for binding in active {
            let binding = binding?;
            let generation = binding.generation.checked_add(1).ok_or_else(|| {
                RoomStoreError::Encode("room-agent generation is exhausted".into())
            })?;
            tx.execute(
                "UPDATE room_agent_bindings SET status = ?3, generation = ?4
                  WHERE room_id = ?1 AND agent_member_id = ?2",
                params![
                    key.as_str(),
                    binding.agent_member_id,
                    AgentBindingStatus::Suspended.as_str(),
                    write_u64_text(generation),
                ],
            )?;
            Self::insert_room_agent_authority_audit_on(
                tx,
                key,
                RoomAgentAuthorityAudit {
                    action: "status",
                    agent_member_id: &binding.agent_member_id,
                    agent_package_id: &binding.agent_package_id,
                    previous_definition_digest: None,
                    agent_definition_digest: &binding.agent_definition_digest,
                    generation,
                    operator_principal_id: actor,
                    decision_id: &binding.decision_id,
                    admission_id: None,
                    outcome: AgentBindingStatus::Suspended.as_str(),
                    reason_code: "room_closed",
                },
                now,
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ActivationPolicy, AuthorizeAgentInput, ContextPolicy, MemoryScope, RoomCloser, RoomStore,
    };

    fn approve(store: &mut SqliteRoomStore, room: &str, agent: &str, digest: &str) -> RoomKey {
        let key = RoomKey::new(room);
        if store.get_including_closed(&key).unwrap().is_none() {
            store
                .create(
                    key.clone(),
                    format!("Room {room}").as_str(),
                    None,
                    Utc::now(),
                )
                .unwrap();
        }
        store
            .authorize_room_agent(
                &key,
                AuthorizeAgentInput {
                    agent_member_id: agent.into(),
                    agent_package_id: "helper".into(),
                    agent_definition_digest: digest.into(),
                    agent_definition_revision: None,
                    display_name: "Helper".into(),
                    owner_member_id: "ann".into(),
                    authorized_by: "operator".into(),
                    activation_policy: ActivationPolicy::Mention,
                    context_policy: ContextPolicy::RoomHistory,
                    memory_scope: MemoryScope::None,
                    requested_capabilities: vec!["read".into()],
                    room_capability_grants: vec!["read".into()],
                    decision_id: format!("decision-{agent}-{digest}"),
                    request_digest: digest.into(),
                },
                Utc::now(),
            )
            .unwrap();
        key
    }

    fn files(names: &[&str]) -> BTreeMap<String, String> {
        names
            .iter()
            .map(|n| (n.to_string(), "hash".into()))
            .collect()
    }

    #[test]
    fn the_files_of_a_definition_stay_while_an_approval_names_them() {
        let mut store = SqliteRoomStore::open_in_memory().unwrap();
        approve(&mut store, "a", "helper", "one");
        store
            .remember_agent_definition("one", &files(&["agent.toml"]))
            .unwrap();
        approve(&mut store, "b", "helper", "two");
        store
            .remember_agent_definition("two", &files(&["agent.toml", "skills/x.md"]))
            .unwrap();
        assert_eq!(
            store.agent_definition_files("one").unwrap(),
            Some(files(&["agent.toml"]))
        );

        approve(&mut store, "a", "helper", "two");
        approve(&mut store, "a", "helper", "three");
        approve(&mut store, "b", "helper", "three");
        store
            .remember_agent_definition("three", &files(&[]))
            .unwrap();
        assert_eq!(store.agent_definition_files("one").unwrap(), None);
        assert_eq!(store.agent_definition_files("two").unwrap(), None);
        assert_eq!(
            store.agent_definition_files("three").unwrap(),
            Some(files(&[]))
        );
    }

    #[test]
    fn closing_a_room_suspends_its_agents_and_leaves_the_other_rooms_alone() {
        let mut store = SqliteRoomStore::open_in_memory().unwrap();
        let closing = approve(&mut store, "closing", "helper", "one");
        approve(&mut store, "closing", "scout", "one");
        approve(&mut store, "other", "helper", "one");
        let (_, marker) = store
            .close_with_marker(&closing, RoomCloser::Operator("principal"), Utc::now())
            .unwrap();

        let rooms = store.rooms_of_agent_package("helper").unwrap();
        let seen: Vec<_> = rooms
            .iter()
            .map(|room| {
                (
                    room.binding.room_id.as_str().to_string(),
                    room.binding.agent_member_id.as_str(),
                    room.open,
                    room.binding.status,
                    room.binding.generation,
                )
            })
            .collect();
        let suspended = AgentBindingStatus::Suspended;
        assert_eq!(
            seen.iter().filter(|room| !room.2).collect::<Vec<_>>(),
            [
                &("closing".to_string(), "helper", false, suspended, 2),
                &("closing".to_string(), "scout", false, suspended, 2),
            ]
        );
        assert!(seen.contains(&(
            "other".to_string(),
            "helper",
            true,
            AgentBindingStatus::Active,
            1
        )));

        let transcript = store
            .get_including_closed(&closing)
            .unwrap()
            .unwrap()
            .transcript;
        assert_eq!(transcript.last().unwrap().seq, marker.seq);
        let audits = transcript
            .iter()
            .filter(|line| line.body.contains("\"reason_code\":\"room_closed\""));
        assert_eq!(audits.count(), 2);
    }
}
