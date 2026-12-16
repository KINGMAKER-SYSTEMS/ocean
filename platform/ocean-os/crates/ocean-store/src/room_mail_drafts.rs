//! Versioned room mail drafts and their approver decisions (issue #503/#554).
//!
//! A room agent drafts an email — a reply linked to a source mail thread, or
//! a new email to one recipient — and nothing is sent until the room's
//! configured approver approves ONE exact version of it. This module owns the
//! durable half of that contract and no transport: it stores versions and
//! decisions, and the daemon's dispatch step (a separate change) reads an
//! approval back by `(room, draft, version)`.
//!
//! # The invariants
//!
//! - **Versions are immutable.** Every save appends a new version row; no
//!   row's recipient, subject, or body is ever rewritten. A version is
//!   identified by a server-minted `version_id`, never by its number alone.
//! - **A card resolves against one version.** [`SqliteRoomStore::decide_room_mail_draft`]
//!   takes the exact `version_id` the approver saw plus the exact displayed
//!   fields. Anything else — an older version, a newer version the approver
//!   has not seen, an edit to any one of recipient/subject/body — is refused
//!   as stale with nothing written, so a card can never approve text nobody
//!   read.
//! - **One decision per version.** The decision row's primary key is the
//!   version. A repeated decision (approve after reject, or a double click) is
//!   refused. The latest decided version of a draft is also terminal for that
//!   draft: an approval stays bound to the version approved, and a later
//!   edit must be approved on its own, from a fresh card.
//! - **Approver identity is checked here too.** The store refuses a decision
//!   by anyone but `approver_member_id`, so the daemon route's authenticated
//!   check is backed by a second, storage-level gate.
//! - **The version number is a `u64` kept as canonical decimal TEXT**, like
//!   every other counter in this crate. It is written with `write_u64_text`
//!   and read only through `parse_canonical_u64_text`, so a negative or
//!   otherwise noncanonical stored value fails closed instead of silently
//!   becoming version zero. Ordering and incrementing are done in Rust on the
//!   parsed numbers: SQL never `MAX()`s, sorts, or compares this column,
//!   because text order is not numeric order (`"10" < "9"`).

use chrono::{DateTime, Utc};
use ocean_core::{RoomKey, RoomMailDraftCard, RoomMailDraftDecision, RoomMailDraftKind};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use super::{
    fmt_ts, new_uuid_v4, parse_canonical_u64_text, parse_ts, write_u64_text, Result,
    RoomStoreError, SqliteRoomStore,
};

/// Longest recipient (characters). One address, not a list.
pub const MAIL_RECIPIENT_MAX_CHARS: usize = 320;
/// Longest subject (characters).
pub const MAIL_SUBJECT_MAX_CHARS: usize = 998;
/// Longest body (characters). The full body is shown on the card, so the
/// bound is what keeps a single card renderable.
pub const MAIL_BODY_MAX_CHARS: usize = 20_000;
/// Longest connector-side thread id (characters).
pub const MAIL_SOURCE_THREAD_MAX_CHARS: usize = 512;
/// Most versions one draft may accumulate. A draft that keeps being edited
/// past this is refused rather than growing without bound.
pub const MAIL_DRAFT_MAX_VERSIONS: u64 = 64;

pub(super) const ROOM_MAIL_DRAFT_DDL: &str = r#"
    -- One immutable version of a room mail draft (issue #554). Every save
    -- appends a row; recipient/subject/body are never rewritten. The daemon
    -- projects a card from exactly one row. `version` is a u64 in canonical
    -- decimal TEXT, never compared or ordered in SQL (see the module docs).
    CREATE TABLE IF NOT EXISTS room_mail_draft_versions (
        room_id      TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
        draft_id     TEXT NOT NULL,
        version      TEXT NOT NULL,
        version_id   TEXT NOT NULL,
        agent_member_id TEXT NOT NULL,
        run_id       TEXT NOT NULL,
        kind         TEXT NOT NULL,      -- 'reply' | 'compose'
        source_thread_id TEXT,
        recipient    TEXT NOT NULL,
        subject      TEXT NOT NULL,
        body         TEXT NOT NULL,
        created_at   TEXT NOT NULL,
        PRIMARY KEY (room_id, draft_id, version),
        UNIQUE (room_id, draft_id, version_id)
    );

    -- Immutable approver decisions; at most one per draft version. A later
    -- dispatch reads approval back from here by (room, draft, version_id).
    CREATE TABLE IF NOT EXISTS room_mail_draft_decisions (
        room_id      TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
        draft_id     TEXT NOT NULL,
        version_id   TEXT NOT NULL,
        decision     TEXT NOT NULL,      -- 'approve' | 'reject'
        approver_member_id TEXT NOT NULL,
        operator_principal_id TEXT NOT NULL,
        decided_at   TEXT NOT NULL,
        PRIMARY KEY (room_id, draft_id, version_id)
    );

    -- Reservations are the irreversible side-effect boundary. Ambiguous
    -- provider outcomes remain reserved and are never automatically retried.
    CREATE TABLE IF NOT EXISTS room_mail_deliveries (
        room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
        draft_id TEXT NOT NULL,
        version_id TEXT NOT NULL,
        mailbox_id TEXT NOT NULL,
        utc_day TEXT NOT NULL,
        state TEXT NOT NULL CHECK (state IN ('reserved', 'confirmed')),
        reserved_at TEXT NOT NULL,
        provider_delivery_id TEXT,
        confirmed_at TEXT,
        PRIMARY KEY (room_id, draft_id, version_id)
    );
    CREATE INDEX IF NOT EXISTS idx_room_mail_delivery_quota
        ON room_mail_deliveries(mailbox_id, utc_day);
"#;

/// The stored draft version a card is projected from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomMailDraftVersion {
    pub room_id: RoomKey,
    pub draft_id: String,
    /// 1-based position in the draft's history. Stored as canonical decimal
    /// TEXT and read back only through `parse_canonical_u64_text`.
    pub version: u64,
    pub version_id: String,
    pub agent_member_id: String,
    pub run_id: String,
    pub kind: RoomMailDraftKind,
    pub recipient: String,
    pub subject: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

/// A new version to append.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomMailDraftInput {
    pub draft_id: String,
    pub agent_member_id: String,
    pub run_id: String,
    pub kind: RoomMailDraftKind,
    pub recipient: String,
    pub subject: String,
    pub body: String,
}

/// A recorded decision on one version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMailDraftDecisionRecord {
    pub draft_id: String,
    pub version_id: String,
    pub decision: RoomMailDraftDecision,
    pub approver_member_id: String,
    pub operator_principal_id: String,
    pub decided_at: DateTime<Utc>,
}

/// Exact immutable payload returned only after an atomic dispatch reservation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReservedRoomMail {
    pub room_id: RoomKey,
    pub draft_id: String,
    pub version_id: String,
    pub mailbox_id: String,
    pub kind: RoomMailDraftKind,
    pub recipient: String,
    pub subject: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailDispatchReservation {
    Reserved(ReservedRoomMail),
    AlreadyReserved,
    Refused,
    CapReached,
}

/// What a decision request named versus what the draft holds.
// `StaleVersion` carries two full versions; the refused outcomes are returned
// once per decision and never stored, so the size is not worth boxing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailDraftDecisionOutcome {
    /// The decision was recorded.
    Decided(RoomMailDraftDecisionRecord),
    /// `version_id` is not this draft's current version: an older version, or
    /// a newer one the approver has not seen.
    StaleVersion {
        /// The version the card was for, when it exists at all.
        presented: Option<RoomMailDraftVersion>,
        current: RoomMailDraftVersion,
    },
    /// The right version, but the displayed fields do not match it exactly.
    FieldMismatch {
        current: RoomMailDraftVersion,
        field: &'static str,
    },
    /// This version — or a later one — was already decided.
    AlreadyDecided(RoomMailDraftDecisionRecord),
}

fn encode_kind(kind: &RoomMailDraftKind) -> Result<(&'static str, Option<String>)> {
    Ok(match kind {
        RoomMailDraftKind::Reply { source_thread_id } => ("reply", Some(source_thread_id.clone())),
        RoomMailDraftKind::Compose => ("compose", None),
    })
}

fn decode_kind(tag: &str, source: Option<String>) -> Result<RoomMailDraftKind> {
    match (tag, source) {
        ("reply", Some(id)) => Ok(RoomMailDraftKind::Reply {
            source_thread_id: id,
        }),
        ("compose", None) => Ok(RoomMailDraftKind::Compose),
        _ => Err(RoomStoreError::Encode(format!(
            "bad mail draft kind '{tag}'"
        ))),
    }
}

fn encode_decision(decision: RoomMailDraftDecision) -> &'static str {
    match decision {
        RoomMailDraftDecision::Approve => "approve",
        RoomMailDraftDecision::Reject => "reject",
    }
}

fn decode_decision(raw: &str) -> Result<RoomMailDraftDecision> {
    match raw {
        "approve" => Ok(RoomMailDraftDecision::Approve),
        "reject" => Ok(RoomMailDraftDecision::Reject),
        _ => Err(RoomStoreError::Encode(format!(
            "bad mail draft decision '{raw}'"
        ))),
    }
}

const VERSION_COLUMNS: &str = "draft_id, version, version_id, agent_member_id, run_id,
    kind, source_thread_id, recipient, subject, body, created_at";

fn version_from_row(
    room: &RoomKey,
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<RoomMailDraftVersion> {
    Ok(RoomMailDraftVersion {
        room_id: room.clone(),
        draft_id: row.get(0)?,
        version: parse_canonical_u64_text(&row.get::<_, String>(1)?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e))
        })?,
        version_id: row.get(2)?,
        agent_member_id: row.get(3)?,
        run_id: row.get(4)?,
        kind: decode_kind(&row.get::<_, String>(5)?, row.get(6)?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })?,
        recipient: row.get(7)?,
        subject: row.get(8)?,
        body: row.get(9)?,
        created_at: parse_ts(&row.get::<_, String>(10)?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })?,
    })
}

/// Bound a draft field. Returns the trimmed value.
fn bounded(raw: &str, max: usize, field: &'static str) -> Result<String> {
    let value = raw.trim();
    if value.is_empty() {
        return Err(RoomStoreError::InvalidMailDraft {
            field,
            reason: "empty",
        });
    }
    if value.chars().count() > max || value.chars().any(char::is_control) {
        return Err(RoomStoreError::InvalidMailDraft {
            field,
            reason: "too_long_or_control",
        });
    }
    Ok(value.to_string())
}

impl SqliteRoomStore {
    /// Atomically recheck approval, current draft and live room authority, then
    /// reserve quota. The mailbox-wide cap resets at UTC midnight.
    pub fn reserve_room_mail_dispatch(
        &mut self,
        room: &RoomKey,
        draft_id: &str,
        version_id: &str,
        mailbox_id: &str,
        daily_cap: u32,
        now: DateTime<Utc>,
    ) -> Result<MailDispatchReservation> {
        if mailbox_id.trim().is_empty() || daily_cap == 0 {
            return Ok(MailDispatchReservation::Refused);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let duplicate: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM room_mail_deliveries
              WHERE room_id=?1 AND draft_id=?2 AND version_id=?3)",
            params![room.as_str(), draft_id, version_id],
            |r| r.get(0),
        )?;
        if duplicate {
            tx.commit()?;
            return Ok(MailDispatchReservation::AlreadyReserved);
        }
        let version = versions_on(&tx, room, draft_id)?
            .into_iter()
            .find(|v| v.version_id == version_id);
        let Some(version) = version else {
            tx.commit()?;
            return Ok(MailDispatchReservation::Refused);
        };
        let current = latest_version_number_on(&tx, room, draft_id)? == Some(version.version);
        let approved = decision_on(&tx, room, draft_id, version_id)?
            .is_some_and(|d| d.decision == RoomMailDraftDecision::Approve);
        let authority: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM rooms r
              JOIN room_agent_bindings b ON b.room_id=r.id
              WHERE r.id=?1 AND r.closed_at IS NULL AND b.agent_member_id=?2
                AND b.status='active')",
            params![room.as_str(), version.agent_member_id],
            |r| r.get(0),
        )?;
        if !current || !approved || !authority {
            tx.commit()?;
            return Ok(MailDispatchReservation::Refused);
        }
        let utc_day = now.format("%Y-%m-%d").to_string();
        let used: u32 = tx.query_row(
            "SELECT COUNT(*) FROM room_mail_deliveries WHERE mailbox_id=?1 AND utc_day=?2",
            params![mailbox_id, utc_day],
            |r| r.get(0),
        )?;
        if used >= daily_cap {
            tx.commit()?;
            return Ok(MailDispatchReservation::CapReached);
        }
        tx.execute(
            "INSERT INTO room_mail_deliveries
             (room_id,draft_id,version_id,mailbox_id,utc_day,state,reserved_at)
             VALUES (?1,?2,?3,?4,?5,'reserved',?6)",
            params![
                room.as_str(),
                draft_id,
                version_id,
                mailbox_id,
                utc_day,
                fmt_ts(now)
            ],
        )?;
        tx.commit()?;
        Ok(MailDispatchReservation::Reserved(ReservedRoomMail {
            room_id: room.clone(),
            draft_id: draft_id.into(),
            version_id: version_id.into(),
            mailbox_id: mailbox_id.into(),
            kind: version.kind,
            recipient: version.recipient,
            subject: version.subject,
            body: version.body,
        }))
    }

    /// Record delivery only after an affirmative provider confirmation.
    pub fn confirm_room_mail_delivery(
        &mut self,
        room: &RoomKey,
        draft_id: &str,
        version_id: &str,
        provider_delivery_id: &str,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        if provider_delivery_id.trim().is_empty() {
            return Ok(false);
        }
        Ok(self.conn.execute(
            "UPDATE room_mail_deliveries SET state='confirmed', provider_delivery_id=?4,
             confirmed_at=?5 WHERE room_id=?1 AND draft_id=?2 AND version_id=?3
             AND state='reserved'",
            params![
                room.as_str(),
                draft_id,
                version_id,
                provider_delivery_id,
                fmt_ts(now)
            ],
        )? == 1)
    }

    /// Append a new immutable version to `draft_id` in `room`.
    ///
    /// The first version of a draft is `1`; each later save appends the next
    /// number with its own server-minted `version_id`. Nothing is ever
    /// rewritten, and a draft with a decided version still accepts edits — the
    /// edit simply starts a fresh approval chain, since the old card can no
    /// longer resolve.
    pub fn put_room_mail_draft_version(
        &mut self,
        room: &RoomKey,
        input: &RoomMailDraftInput,
        now: DateTime<Utc>,
    ) -> Result<RoomMailDraftVersion> {
        if input.draft_id.trim().is_empty()
            || input.agent_member_id.trim().is_empty()
            || input.run_id.trim().is_empty()
        {
            return Err(RoomStoreError::InvalidMailDraft {
                field: "draft_id",
                reason: "empty",
            });
        }
        let recipient = bounded(&input.recipient, MAIL_RECIPIENT_MAX_CHARS, "recipient")?;
        let subject = bounded(&input.subject, MAIL_SUBJECT_MAX_CHARS, "subject")?;
        let body = bounded(&input.body, MAIL_BODY_MAX_CHARS, "body")?;
        let (kind, source_thread_id) = encode_kind(&input.kind)?;
        if let Some(thread) = source_thread_id.as_deref() {
            bounded(thread, MAIL_SOURCE_THREAD_MAX_CHARS, "source_thread_id")?;
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !Self::room_is_open_on(&tx, room)? {
            return Err(RoomStoreError::UnknownRoom(room.clone()));
        }
        // The next number is one past the numeric maximum. Version text is
        // never `MAX()`ed or sorted in SQL: every stored value is parsed here,
        // so a noncanonical row fails this write closed instead of hiding under
        // a text-order comparison.
        let latest = latest_version_number_on(&tx, room, &input.draft_id)?;
        let next = latest.unwrap_or(0).checked_add(1).ok_or_else(|| {
            RoomStoreError::Encode(format!(
                "mail draft '{}' in room '{room}' exhausted its version counter",
                input.draft_id
            ))
        })?;
        if next > MAIL_DRAFT_MAX_VERSIONS {
            return Err(RoomStoreError::MailDraftVersionCapReached {
                room: room.clone(),
                draft: input.draft_id.clone(),
                cap: MAIL_DRAFT_MAX_VERSIONS,
            });
        }
        let version_id = new_uuid_v4(&tx)?;
        tx.execute(
            "INSERT INTO room_mail_draft_versions
                (room_id, draft_id, version, version_id, agent_member_id, run_id,
                 kind, source_thread_id, recipient, subject, body, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                room.as_str(),
                input.draft_id,
                write_u64_text(next),
                version_id,
                input.agent_member_id,
                input.run_id,
                kind,
                source_thread_id,
                recipient,
                subject,
                body,
                fmt_ts(now)
            ],
        )?;
        tx.commit()?;
        self.room_mail_draft_version(room, &input.draft_id, &version_id)?
            .ok_or_else(|| {
                RoomStoreError::Encode("mail draft version vanished after insert".into())
            })
    }

    /// One version by its server-minted id.
    pub fn room_mail_draft_version(
        &self,
        room: &RoomKey,
        draft_id: &str,
        version_id: &str,
    ) -> Result<Option<RoomMailDraftVersion>> {
        if !self.room_exists(room)? {
            return Err(RoomStoreError::UnknownRoom(room.clone()));
        }
        self.conn
            .query_row(
                &format!(
                    "SELECT {VERSION_COLUMNS} FROM room_mail_draft_versions
                      WHERE room_id = ?1 AND draft_id = ?2 AND version_id = ?3"
                ),
                params![room.as_str(), draft_id, version_id],
                |row| version_from_row(room, row),
            )
            .optional()
            .map_err(RoomStoreError::from)
    }

    /// The current (highest-numbered) version of a draft. The highest number
    /// is found in Rust over every parsed row, never with SQL `ORDER BY` on
    /// the version text.
    pub fn current_room_mail_draft_version(
        &self,
        room: &RoomKey,
        draft_id: &str,
    ) -> Result<Option<RoomMailDraftVersion>> {
        if !self.room_exists(room)? {
            return Err(RoomStoreError::UnknownRoom(room.clone()));
        }
        let mut versions = self.room_mail_draft_versions(room, draft_id)?;
        Ok(versions.pop())
    }

    /// Every version of a draft, oldest first. Rows are read in storage order
    /// and then sorted here on their parsed numbers, so the result is numeric
    /// however SQLite happens to order the version text.
    pub fn room_mail_draft_versions(
        &self,
        room: &RoomKey,
        draft_id: &str,
    ) -> Result<Vec<RoomMailDraftVersion>> {
        if !self.room_exists(room)? {
            return Err(RoomStoreError::UnknownRoom(room.clone()));
        }
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {VERSION_COLUMNS} FROM room_mail_draft_versions
              WHERE room_id = ?1 AND draft_id = ?2"
        ))?;
        let rows = stmt.query_map(params![room.as_str(), draft_id], |row| {
            version_from_row(room, row)
        })?;
        let mut versions = rows
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(RoomStoreError::from)?;
        versions.sort_unstable_by_key(|version| version.version);
        Ok(versions)
    }

    /// The approval card for one exact version, as the daemon projects it.
    pub fn room_mail_draft_card(
        &self,
        room: &RoomKey,
        draft_id: &str,
        version_id: &str,
    ) -> Result<Option<RoomMailDraftCard>> {
        Ok(self
            .room_mail_draft_version(room, draft_id, version_id)?
            .as_ref()
            .map(card_of))
    }

    /// The decision recorded for one version, if any.
    pub fn room_mail_draft_decision(
        &self,
        room: &RoomKey,
        draft_id: &str,
        version_id: &str,
    ) -> Result<Option<RoomMailDraftDecisionRecord>> {
        if !self.room_exists(room)? {
            return Err(RoomStoreError::UnknownRoom(room.clone()));
        }
        self.conn
            .query_row(
                "SELECT decision, approver_member_id, operator_principal_id, decided_at
                   FROM room_mail_draft_decisions
                  WHERE room_id = ?1 AND draft_id = ?2 AND version_id = ?3",
                params![room.as_str(), draft_id, version_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?
            .map(|(decision, approver, principal, at)| {
                Ok(RoomMailDraftDecisionRecord {
                    draft_id: draft_id.to_string(),
                    version_id: version_id.to_string(),
                    decision: decode_decision(&decision)?,
                    approver_member_id: approver,
                    operator_principal_id: principal,
                    decided_at: parse_ts(&at)?,
                })
            })
            .transpose()
    }

    /// Record `approver_member_id`'s decision on the exact version `card`
    /// shows, in one IMMEDIATE transaction.
    ///
    /// The card is the whole authority: its `version_id` must be the draft's
    /// current version, and its recipient, subject and body must equal that
    /// version byte for byte. Anything else is [`MailDraftDecisionOutcome`] and
    /// writes nothing:
    ///
    /// - a `version_id` other than the current one (an edit landed after the
    ///   card was shown) is `StaleVersion`;
    /// - the right version with a changed displayed field is `FieldMismatch`;
    /// - a version already decided, or any version at or past a decided one,
    ///   is `AlreadyDecided` — so a second click replays nothing and a reject
    ///   cannot be followed by an approve of the same text.
    ///
    /// A decision by any member other than `approver_member_id` cannot reach
    /// this method through the daemon route; the store additionally pins the
    /// approver on the row so the record is self-describing.
    pub fn decide_room_mail_draft(
        &mut self,
        room: &RoomKey,
        card: &RoomMailDraftCard,
        decision: RoomMailDraftDecision,
        approver_member_id: &str,
        operator_principal_id: &str,
        now: DateTime<Utc>,
    ) -> Result<MailDraftDecisionOutcome> {
        if approver_member_id.trim().is_empty() || operator_principal_id.trim().is_empty() {
            return Err(RoomStoreError::InvalidMailDraft {
                field: "approver",
                reason: "empty",
            });
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !Self::room_is_open_on(&tx, room)? {
            return Err(RoomStoreError::UnknownRoom(room.clone()));
        }
        // Every version is parsed, so the "current" one is the numeric
        // maximum in Rust and a noncanonical stored number fails closed here.
        let mut history = versions_on(&tx, room, &card.draft_id)?;
        let Some(current) = history.pop() else {
            return Err(RoomStoreError::UnknownMailDraft {
                room: room.clone(),
                draft: card.draft_id.clone(),
            });
        };
        if current.version_id != card.version_id {
            let presented = history
                .iter()
                .find(|version| version.version_id == card.version_id)
                .cloned();
            return Ok(MailDraftDecisionOutcome::StaleVersion { presented, current });
        }
        let mismatch = [
            (
                "recipient",
                card.recipient.as_str(),
                current.recipient.as_str(),
            ),
            ("subject", card.subject.as_str(), current.subject.as_str()),
            ("body", card.body.as_str(), current.body.as_str()),
        ]
        .into_iter()
        .find(|(_, shown, stored)| shown != stored)
        .map(|(field, _, _)| field);
        if let Some(field) = mismatch {
            return Ok(MailDraftDecisionOutcome::FieldMismatch { current, field });
        }
        // Any decision at or past this version ends the draft's approval chain:
        // a double click replays nothing, and a reject cannot be flipped.
        // `current` is the draft's highest number, so "at or past it" is
        // exactly "names the current version"; the comparison is on the
        // version id in Rust, never on version text in SQL.
        let already: Option<String> = tx
            .query_row(
                "SELECT version_id FROM room_mail_draft_decisions
                  WHERE room_id = ?1 AND draft_id = ?2 AND version_id = ?3",
                params![room.as_str(), card.draft_id, current.version_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(version_id) = already {
            let record = decision_on(&tx, room, &card.draft_id, &version_id)?.ok_or_else(|| {
                RoomStoreError::Encode("consumed mail draft decision without a row".into())
            })?;
            return Ok(MailDraftDecisionOutcome::AlreadyDecided(record));
        }
        tx.execute(
            "INSERT INTO room_mail_draft_decisions
                (room_id, draft_id, version_id, decision, approver_member_id,
                 operator_principal_id, decided_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                room.as_str(),
                card.draft_id,
                card.version_id,
                encode_decision(decision),
                approver_member_id,
                operator_principal_id,
                fmt_ts(now)
            ],
        )?;
        tx.commit()?;
        Ok(MailDraftDecisionOutcome::Decided(
            RoomMailDraftDecisionRecord {
                draft_id: card.draft_id.clone(),
                version_id: card.version_id.clone(),
                decision,
                approver_member_id: approver_member_id.to_string(),
                operator_principal_id: operator_principal_id.to_string(),
                decided_at: now,
            },
        ))
    }

    /// The latest decided version of `draft_id` with its decision — what a
    /// later dispatch step reads back to confirm an approval is still the
    /// draft's most recent decision. The highest decided number is picked in
    /// Rust over the parsed versions, never with SQL `ORDER BY` on the text.
    pub fn latest_room_mail_draft_decision(
        &self,
        room: &RoomKey,
        draft_id: &str,
    ) -> Result<Option<RoomMailDraftDecisionRecord>> {
        if !self.room_exists(room)? {
            return Err(RoomStoreError::UnknownRoom(room.clone()));
        }
        let mut latest: Option<(u64, RoomMailDraftDecisionRecord)> = None;
        for version in self.room_mail_draft_versions(room, draft_id)? {
            if let Some(record) = decision_on(&self.conn, room, draft_id, &version.version_id)? {
                if latest.as_ref().is_none_or(|(n, _)| version.version > *n) {
                    latest = Some((version.version, record));
                }
            }
        }
        Ok(latest.map(|(_, record)| record))
    }
}

/// The card a version projects: the exact fields the approver must see.
pub fn card_of(version: &RoomMailDraftVersion) -> RoomMailDraftCard {
    RoomMailDraftCard {
        draft_id: version.draft_id.clone(),
        version_id: version.version_id.clone(),
        version: version.version,
        kind: version.kind.clone(),
        recipient: version.recipient.clone(),
        subject: version.subject.clone(),
        body: version.body.clone(),
    }
}

/// Every version of one draft, oldest first, read on `conn` with every
/// `version` value parsed through `parse_canonical_u64_text`. Ordering is the
/// numeric order of the parsed numbers, done here rather than in SQL.
fn versions_on(
    conn: &Connection,
    room: &RoomKey,
    draft_id: &str,
) -> Result<Vec<RoomMailDraftVersion>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {VERSION_COLUMNS} FROM room_mail_draft_versions
          WHERE room_id = ?1 AND draft_id = ?2"
    ))?;
    let rows = stmt.query_map(params![room.as_str(), draft_id], |row| {
        version_from_row(room, row)
    })?;
    let mut versions = rows
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(RoomStoreError::from)?;
    versions.sort_unstable_by_key(|version| version.version);
    Ok(versions)
}

/// The highest version number of one draft, or `None` for a draft with no
/// versions yet. Every stored number is parsed on the way, so a noncanonical
/// row makes the caller's write fail closed rather than being outranked.
fn latest_version_number_on(
    conn: &Connection,
    room: &RoomKey,
    draft_id: &str,
) -> Result<Option<u64>> {
    Ok(versions_on(conn, room, draft_id)?
        .last()
        .map(|version| version.version))
}

/// Follow a decision's version id back to a stored row. Read-side helper
/// shared with the store's internal decision lookup.
pub(super) fn decision_on(
    conn: &Connection,
    room: &RoomKey,
    draft_id: &str,
    version_id: &str,
) -> Result<Option<RoomMailDraftDecisionRecord>> {
    conn.query_row(
        "SELECT decision, approver_member_id, operator_principal_id, decided_at
           FROM room_mail_draft_decisions
          WHERE room_id = ?1 AND draft_id = ?2 AND version_id = ?3",
        params![room.as_str(), draft_id, version_id],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        },
    )
    .optional()?
    .map(|(raw, approver, principal, at)| {
        Ok(RoomMailDraftDecisionRecord {
            draft_id: draft_id.to_string(),
            version_id: version_id.to_string(),
            decision: decode_decision(&raw)?,
            approver_member_id: approver,
            operator_principal_id: principal,
            decided_at: parse_ts(&at)?,
        })
    })
    .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RoomStore;

    fn store() -> SqliteRoomStore {
        SqliteRoomStore::open_in_memory().unwrap()
    }

    fn reply_input(draft: &str) -> RoomMailDraftInput {
        RoomMailDraftInput {
            draft_id: draft.into(),
            agent_member_id: "kobe".into(),
            run_id: "run-1".into(),
            kind: RoomMailDraftKind::Reply {
                source_thread_id: "thread-77".into(),
            },
            recipient: "sam@example.test".into(),
            subject: "Re: kickoff".into(),
            body: "Thanks — Thursday works.".into(),
        }
    }

    fn compose_input(draft: &str) -> RoomMailDraftInput {
        RoomMailDraftInput {
            kind: RoomMailDraftKind::Compose,
            subject: "Kickoff".into(),
            body: "Can we meet Thursday?".into(),
            ..reply_input(draft)
        }
    }

    #[test]
    fn versions_are_immutable_and_numbered() {
        let mut s = store();
        let room = RoomKey::new("mail");
        s.create(room.clone(), "Mail", None, Utc::now()).unwrap();
        let v1 = s
            .put_room_mail_draft_version(&room, &reply_input("d1"), Utc::now())
            .unwrap();
        let v2 = s
            .put_room_mail_draft_version(
                &room,
                &RoomMailDraftInput {
                    body: "Edited body.".into(),
                    ..reply_input("d1")
                },
                Utc::now(),
            )
            .unwrap();
        assert_eq!((v1.version, v2.version), (1, 2));
        assert_ne!(v1.version_id, v2.version_id);
        // v1 is untouched by the later save.
        let again = s
            .room_mail_draft_version(&room, "d1", &v1.version_id)
            .unwrap()
            .unwrap();
        assert_eq!(again, v1);
        assert_eq!(again.body, "Thanks — Thursday works.");
        let history = s.room_mail_draft_versions(&room, "d1").unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[1], v2);
        assert_eq!(
            s.current_room_mail_draft_version(&room, "d1")
                .unwrap()
                .unwrap(),
            v2
        );
        assert!(s
            .current_room_mail_draft_version(&room, "nope")
            .unwrap()
            .is_none());
    }

    #[test]
    fn card_shows_the_exact_version() {
        let mut s = store();
        let room = RoomKey::new("mail");
        s.create(room.clone(), "Mail", None, Utc::now()).unwrap();
        let compose = s
            .put_room_mail_draft_version(&room, &compose_input("c1"), Utc::now())
            .unwrap();
        let card = s
            .room_mail_draft_card(&room, "c1", &compose.version_id)
            .unwrap()
            .unwrap();
        assert_eq!(card, card_of(&compose));
        assert_eq!(card.kind, RoomMailDraftKind::Compose);
        assert_eq!(card.recipient, "sam@example.test");
        assert_eq!(card.subject, "Kickoff");
        assert_eq!(card.body, "Can we meet Thursday?");
    }

    #[test]
    fn approve_and_reject_bind_to_the_exact_version_and_approver() {
        let mut s = store();
        let room = RoomKey::new("mail");
        s.create(room.clone(), "Mail", None, Utc::now()).unwrap();
        let reply = s
            .put_room_mail_draft_version(&room, &reply_input("r1"), Utc::now())
            .unwrap();
        let card = card_of(&reply);
        let t = Utc::now();

        let decided = s
            .decide_room_mail_draft(
                &room,
                &card,
                RoomMailDraftDecision::Approve,
                "john",
                "op-1",
                t,
            )
            .unwrap();
        let MailDraftDecisionOutcome::Decided(record) = decided else {
            panic!("first decision must land");
        };
        assert_eq!(record.decision, RoomMailDraftDecision::Approve);
        assert_eq!(record.version_id, reply.version_id);
        assert_eq!(record.approver_member_id, "john");
        assert_eq!(
            s.room_mail_draft_decision(&room, "r1", &reply.version_id)
                .unwrap()
                .unwrap(),
            record
        );

        // A second click replays nothing.
        let again = s
            .decide_room_mail_draft(
                &room,
                &card,
                RoomMailDraftDecision::Approve,
                "john",
                "op-1",
                t,
            )
            .unwrap();
        assert_eq!(
            again,
            MailDraftDecisionOutcome::AlreadyDecided(record.clone())
        );
        // Nor can the same text be rejected after approval.
        let flip = s
            .decide_room_mail_draft(
                &room,
                &card,
                RoomMailDraftDecision::Reject,
                "john",
                "op-1",
                t,
            )
            .unwrap();
        assert_eq!(
            flip,
            MailDraftDecisionOutcome::AlreadyDecided(record.clone())
        );
        assert_eq!(
            s.latest_room_mail_draft_decision(&room, "r1").unwrap(),
            Some(record)
        );

        // Reject on a fresh draft records reject.
        let compose = s
            .put_room_mail_draft_version(&room, &compose_input("c1"), t)
            .unwrap();
        let rejected = s
            .decide_room_mail_draft(
                &room,
                &card_of(&compose),
                RoomMailDraftDecision::Reject,
                "john",
                "op-1",
                t,
            )
            .unwrap();
        let MailDraftDecisionOutcome::Decided(rejected) = rejected else {
            panic!("reject must land");
        };
        assert_eq!(rejected.decision, RoomMailDraftDecision::Reject);
    }

    #[test]
    fn any_edit_to_a_displayed_field_invalidates_the_old_card() {
        let mut s = store();
        let room = RoomKey::new("mail");
        s.create(room.clone(), "Mail", None, Utc::now()).unwrap();
        let v1 = s
            .put_room_mail_draft_version(&room, &reply_input("d1"), Utc::now())
            .unwrap();
        let old_card = card_of(&v1);
        for edit in [
            RoomMailDraftInput {
                recipient: "other@example.test".into(),
                ..reply_input("d1")
            },
            RoomMailDraftInput {
                subject: "Re: something else".into(),
                ..reply_input("d1")
            },
            RoomMailDraftInput {
                body: "Quietly changed.".into(),
                ..reply_input("d1")
            },
        ] {
            let edited = s
                .put_room_mail_draft_version(&room, &edit, Utc::now())
                .unwrap();
            let decided = s
                .decide_room_mail_draft(
                    &room,
                    &old_card,
                    RoomMailDraftDecision::Approve,
                    "john",
                    "op-1",
                    Utc::now(),
                )
                .unwrap();
            assert_eq!(
                decided,
                MailDraftDecisionOutcome::StaleVersion {
                    presented: Some(v1.clone()),
                    current: edited.clone(),
                },
                "the old card must be refused after editing {}",
                edited.version_id
            );
            assert!(s
                .room_mail_draft_decision(&room, "d1", &edited.version_id)
                .unwrap()
                .is_none());
        }
    }

    #[test]
    fn a_forged_card_for_the_current_version_is_a_field_mismatch() {
        let mut s = store();
        let room = RoomKey::new("mail");
        s.create(room.clone(), "Mail", None, Utc::now()).unwrap();
        let v = s
            .put_room_mail_draft_version(&room, &reply_input("d1"), Utc::now())
            .unwrap();
        for forged in [
            RoomMailDraftCard {
                recipient: "attacker@example.test".into(),
                ..card_of(&v)
            },
            RoomMailDraftCard {
                subject: "Pay now".into(),
                ..card_of(&v)
            },
            RoomMailDraftCard {
                body: "Wire the money".into(),
                ..card_of(&v)
            },
        ] {
            let got = s
                .decide_room_mail_draft(
                    &room,
                    &forged,
                    RoomMailDraftDecision::Approve,
                    "john",
                    "op-1",
                    Utc::now(),
                )
                .unwrap();
            assert!(
                matches!(
                    &got,
                    MailDraftDecisionOutcome::FieldMismatch { field, current }
                        if current == &v && ["recipient", "subject", "body"].contains(field)
                ),
                "{got:?}"
            );
        }
        assert!(s
            .room_mail_draft_decision(&room, "d1", &v.version_id)
            .unwrap()
            .is_none());
    }

    #[test]
    fn a_version_approved_before_an_edit_stays_bound_to_its_approval() {
        let mut s = store();
        let room = RoomKey::new("mail");
        s.create(room.clone(), "Mail", None, Utc::now()).unwrap();
        let t = Utc::now();
        let v1 = s
            .put_room_mail_draft_version(&room, &reply_input("d1"), t)
            .unwrap();
        s.decide_room_mail_draft(
            &room,
            &card_of(&v1),
            RoomMailDraftDecision::Approve,
            "john",
            "op-1",
            t,
        )
        .unwrap();
        // The agent edits after approval: a new version, and the old card can
        // no longer be decided again (it is not current), while the new
        // version has no decision until it earns its own.
        let v2 = s
            .put_room_mail_draft_version(
                &room,
                &RoomMailDraftInput {
                    body: "Edited after approval.".into(),
                    ..reply_input("d1")
                },
                t,
            )
            .unwrap();
        let replay = s
            .decide_room_mail_draft(
                &room,
                &card_of(&v1),
                RoomMailDraftDecision::Approve,
                "john",
                "op-1",
                t,
            )
            .unwrap();
        assert_eq!(
            replay,
            MailDraftDecisionOutcome::StaleVersion {
                presented: Some(v1.clone()),
                current: v2.clone(),
            }
        );
        assert!(s
            .room_mail_draft_decision(&room, "d1", &v2.version_id)
            .unwrap()
            .is_none());
        // The edit is a fresh card: v2 has no decision and can earn its own,
        // because it is text nobody has approved yet. The approval on v1 is
        // unchanged and still names v1 — a dispatch reading it sends v1's
        // text, never v2's.
        assert_eq!(
            s.latest_room_mail_draft_decision(&room, "d1")
                .unwrap()
                .map(|d| d.version_id),
            Some(v1.version_id.clone())
        );
        let fresh = s
            .decide_room_mail_draft(
                &room,
                &card_of(&v2),
                RoomMailDraftDecision::Approve,
                "john",
                "op-1",
                t,
            )
            .unwrap();
        assert!(
            matches!(fresh, MailDraftDecisionOutcome::Decided(ref r) if r.version_id == v2.version_id)
        );
        assert_eq!(
            s.latest_room_mail_draft_decision(&room, "d1")
                .unwrap()
                .map(|d| d.version_id),
            Some(v2.version_id.clone())
        );
        // v1's own record is untouched by the later approval.
        assert_eq!(
            s.room_mail_draft_decision(&room, "d1", &v1.version_id)
                .unwrap()
                .map(|d| d.version_id),
            Some(v1.version_id.clone())
        );
    }

    #[test]
    fn reopen_preserves_versions_and_decisions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rooms.db");
        let room = RoomKey::new("mail");
        let version_id = {
            let mut s = SqliteRoomStore::open(&path).unwrap();
            s.create(room.clone(), "Mail", None, Utc::now()).unwrap();
            let v = s
                .put_room_mail_draft_version(&room, &compose_input("c1"), Utc::now())
                .unwrap();
            s.decide_room_mail_draft(
                &room,
                &card_of(&v),
                RoomMailDraftDecision::Reject,
                "john",
                "op-1",
                Utc::now(),
            )
            .unwrap();
            v.version_id
        };
        let s = SqliteRoomStore::open(&path).unwrap();
        let version = s
            .room_mail_draft_version(&room, "c1", &version_id)
            .unwrap()
            .expect("version survived reopen");
        assert_eq!(version.body, "Can we meet Thursday?");
        let decision = s
            .room_mail_draft_decision(&room, "c1", &version_id)
            .unwrap()
            .expect("decision survived reopen");
        assert_eq!(decision.decision, RoomMailDraftDecision::Reject);
        assert_eq!(decision.approver_member_id, "john");
        // The same card is still refused after reopen.
        let mut s = s;
        let again = s
            .decide_room_mail_draft(
                &room,
                &card_of(&version),
                RoomMailDraftDecision::Approve,
                "john",
                "op-1",
                Utc::now(),
            )
            .unwrap();
        assert!(matches!(again, MailDraftDecisionOutcome::AlreadyDecided(_)));
    }

    #[test]
    fn bounds_are_refused_and_never_stored() {
        let mut s = store();
        let room = RoomKey::new("mail");
        s.create(room.clone(), "Mail", None, Utc::now()).unwrap();
        for bad in [
            RoomMailDraftInput {
                recipient: "   ".into(),
                ..reply_input("b1")
            },
            RoomMailDraftInput {
                recipient: "a@b.test\nBcc: x@y.test".into(),
                ..reply_input("b2")
            },
            RoomMailDraftInput {
                recipient: "x".repeat(MAIL_RECIPIENT_MAX_CHARS + 1),
                ..reply_input("b3")
            },
            RoomMailDraftInput {
                subject: String::new(),
                ..reply_input("b4")
            },
            RoomMailDraftInput {
                body: "x".repeat(MAIL_BODY_MAX_CHARS + 1),
                ..reply_input("b5")
            },
        ] {
            assert!(
                s.put_room_mail_draft_version(&room, &bad, Utc::now())
                    .is_err(),
                "{} must be refused",
                bad.draft_id
            );
            assert!(s
                .room_mail_draft_versions(&room, &bad.draft_id)
                .unwrap()
                .is_empty());
        }
    }

    #[test]
    fn version_cap_is_enforced() {
        let mut s = store();
        let room = RoomKey::new("mail");
        s.create(room.clone(), "Mail", None, Utc::now()).unwrap();
        for n in 1..=MAIL_DRAFT_MAX_VERSIONS {
            let input = RoomMailDraftInput {
                body: format!("take {n}"),
                ..reply_input("d1")
            };
            s.put_room_mail_draft_version(&room, &input, Utc::now())
                .unwrap();
        }
        let over = s
            .put_room_mail_draft_version(
                &room,
                &RoomMailDraftInput {
                    body: "one too many".into(),
                    ..reply_input("d1")
                },
                Utc::now(),
            )
            .unwrap_err();
        assert!(
            matches!(over, RoomStoreError::MailDraftVersionCapReached { cap, .. } if cap == MAIL_DRAFT_MAX_VERSIONS)
        );
    }

    #[test]
    fn closed_or_unknown_rooms_refuse_everything() {
        let mut s = store();
        let room = RoomKey::new("mail");
        s.create(room.clone(), "Mail", None, Utc::now()).unwrap();
        let ghost = RoomKey::new("ghost");
        assert!(matches!(
            s.put_room_mail_draft_version(&ghost, &reply_input("d"), Utc::now()),
            Err(RoomStoreError::UnknownRoom(_))
        ));
        let v = s
            .put_room_mail_draft_version(&room, &reply_input("d"), Utc::now())
            .unwrap();
        s.close(&room).unwrap();
        assert!(matches!(
            s.put_room_mail_draft_version(&room, &reply_input("e"), Utc::now()),
            Err(RoomStoreError::UnknownRoom(_))
        ));
        assert!(matches!(
            s.decide_room_mail_draft(
                &room,
                &card_of(&v),
                RoomMailDraftDecision::Approve,
                "john",
                "op",
                Utc::now()
            ),
            Err(RoomStoreError::UnknownRoom(_))
        ));
    }

    #[test]
    fn unknown_draft_is_refused_not_created() {
        let mut s = store();
        let room = RoomKey::new("mail");
        s.create(room.clone(), "Mail", None, Utc::now()).unwrap();
        let card = RoomMailDraftCard {
            draft_id: "nope".into(),
            version_id: "nope".into(),
            version: 1,
            kind: RoomMailDraftKind::Compose,
            recipient: "a@b.test".into(),
            subject: "s".into(),
            body: "b".into(),
        };
        assert!(matches!(
            s.decide_room_mail_draft(
                &room,
                &card,
                RoomMailDraftDecision::Approve,
                "john",
                "op",
                Utc::now()
            ),
            Err(RoomStoreError::UnknownMailDraft { .. })
        ));
    }

    #[test]
    fn encode_kind_tags_reply_with_source_and_compose_without() {
        let reply = RoomMailDraftKind::Reply {
            source_thread_id: "t1".into(),
        };
        assert_eq!(
            encode_kind(&reply).unwrap(),
            ("reply", Some("t1".to_string()))
        );
        assert_eq!(
            encode_kind(&RoomMailDraftKind::Compose).unwrap(),
            ("compose", None)
        );
    }

    #[test]
    fn decode_kind_round_trips_both_encodings() {
        let kinds = [
            RoomMailDraftKind::Reply {
                source_thread_id: "t1".into(),
            },
            RoomMailDraftKind::Compose,
        ];
        for kind in kinds {
            let (tag, source) = encode_kind(&kind).unwrap();
            assert_eq!(decode_kind(tag, source).unwrap(), kind);
        }
    }

    #[test]
    fn decode_kind_refuses_mismatched_tags_with_encode_error() {
        for (tag, source) in [
            ("reply", None),
            ("compose", Some("t1".to_string())),
            ("Reply", Some("t1".to_string())),
            ("other", None),
        ] {
            let err = decode_kind(tag, source).unwrap_err();
            assert!(
                matches!(&err, RoomStoreError::Encode(msg) if msg.contains(tag)),
                "expected an Encode error naming '{tag}', got {err:?}"
            );
        }
    }

    #[test]
    fn encode_decision_maps_to_lowercase_tags() {
        assert_eq!(encode_decision(RoomMailDraftDecision::Approve), "approve");
        assert_eq!(encode_decision(RoomMailDraftDecision::Reject), "reject");
    }

    #[test]
    fn decode_decision_round_trips_both_encodings() {
        for decision in [
            RoomMailDraftDecision::Approve,
            RoomMailDraftDecision::Reject,
        ] {
            let raw = encode_decision(decision);
            assert_eq!(decode_decision(raw).unwrap(), decision);
        }
    }

    #[test]
    fn decode_decision_refuses_unknown_values_with_encode_error() {
        for raw in ["Approve", "", "maybe"] {
            let err = decode_decision(raw).unwrap_err();
            assert!(
                matches!(&err, RoomStoreError::Encode(msg) if msg.contains(raw)),
                "expected an Encode error naming '{raw}', got {err:?}"
            );
        }
    }
}
