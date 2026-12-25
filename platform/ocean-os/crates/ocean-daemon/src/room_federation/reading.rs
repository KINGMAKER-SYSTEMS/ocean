//! Reads the stream of a shared room, and tells a damaged message from a failure.
//!
//! The room may go on behind a message only if the message itself is at fault. So
//! that is decided here, from the bytes of one complete event and before anything
//! else is asked, and only for an event that names this room and its own number.
//! Whatever fails later (the roster, the local database, the connection) cannot
//! make a [`Damage`].

use std::{collections::VecDeque, fmt};

use chrono::{DateTime, Utc};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::Value;
use tokio_stream::{Stream, StreamExt};

use super::{parse_canonical_u64, BridgeError, MessagePayload, WireLedgerRow, BODY_LIMIT};
use ocean_core::RoomKey;

/// An event with more data than this is read to its end and not kept.
const EVENT_LIMIT: usize = BODY_LIMIT;
/// An event that is longer than this has no end: the connection is given up.
const ENDLESS: usize = 16 * 1024 * 1024;
/// More than any name or number in the stream has.
const FIELD_LIMIT: usize = 64;

/// The events of one connection.
pub(super) struct Events<S> {
    bytes: S,
    unread: VecDeque<u8>,
    reader: Reader,
}

impl<S, B, E> Events<S>
where
    S: Stream<Item = Result<B, E>> + Unpin,
    B: AsRef<[u8]>,
{
    pub(super) fn new(bytes: S) -> Self {
        Self {
            bytes,
            unread: VecDeque::new(),
            reader: Reader::default(),
        }
    }

    /// The next complete event. None when the connection is over; what had arrived
    /// of an event until then is dropped. May be cancelled.
    pub(super) async fn next(&mut self) -> Option<Event> {
        loop {
            while let Some(byte) = self.unread.pop_front() {
                if let Some(event) = self.reader.push(byte) {
                    return Some(event);
                }
            }
            if self.reader.size > ENDLESS {
                return None;
            }
            self.unread.extend(self.bytes.next().await?.ok()?.as_ref());
        }
    }
}

/// Takes a stream of server-sent events apart, byte by byte.
#[derive(Default)]
struct Reader {
    event: Event,
    size: usize,
    name: Vec<u8>,
    part: Part,
    after_return: bool,
}

#[derive(Default, PartialEq)]
enum Part {
    #[default]
    Name,
    /// Behind the colon, where one space does not count.
    Start,
    Value,
}

impl Reader {
    fn push(&mut self, byte: u8) -> Option<Event> {
        self.size += 1;
        let second_half = std::mem::replace(&mut self.after_return, byte == b'\r');
        if byte == b'\r' || byte == b'\n' {
            return if second_half && byte == b'\n' {
                None
            } else {
                self.end_line()
            };
        }
        match self.part {
            Part::Name if byte == b':' => self.part = Part::Start,
            Part::Name => keep(&mut self.name, byte),
            Part::Start if byte == b' ' => self.part = Part::Value,
            Part::Start | Part::Value => {
                self.part = Part::Value;
                match &self.name[..] {
                    b"event" => keep(&mut self.event.name, byte),
                    b"id" => keep(&mut self.event.id, byte),
                    b"data" => self.event.data.push(byte),
                    _ => {}
                }
            }
        }
        None
    }

    fn end_line(&mut self) -> Option<Event> {
        let name = std::mem::take(&mut self.name);
        if std::mem::take(&mut self.part) == Part::Name && name.is_empty() {
            self.size = 0;
            let event = std::mem::take(&mut self.event);
            return (!event.name.is_empty() || !event.data.is_empty()).then_some(event);
        }
        if name == b"data" {
            self.event.data.push(b'\n');
        }
        None
    }
}

fn keep(field: &mut Vec<u8>, byte: u8) {
    if field.len() < FIELD_LIMIT {
        field.push(byte);
    }
}

/// One complete event.
#[derive(Default)]
pub(super) struct Event {
    name: Vec<u8>,
    id: Vec<u8>,
    data: Data,
}

impl Event {
    pub(super) fn name(&self) -> &str {
        std::str::from_utf8(&self.name).unwrap_or_default()
    }

    /// The data of an event other than a message.
    pub(super) fn json<T: DeserializeOwned>(&self) -> Result<T, BridgeError> {
        match &self.data {
            Data::Whole(data) => serde_json::from_slice(data).map_err(|_| BridgeError::Protocol),
            Data::TooLarge(_) => Err(BridgeError::Protocol),
        }
    }

    /// The row of the ledger in this event. None unless the event says itself that
    /// it belongs to `room` and which number it has: a row of another room, or one
    /// of which nobody knows the number, must not move this room.
    pub(super) fn row(&self, room: &RoomKey) -> Option<Row> {
        let (outline, content) = match &self.data {
            Data::Whole(data) => (
                Outline::of(data),
                serde_json::from_slice(data).map_err(|_| Damage::Unreadable),
            ),
            Data::TooLarge(outline) => (outline.end(), Err(Damage::TooLarge)),
        };
        let label: Label = serde_json::from_slice(&outline).ok()?;
        let of_this_room = label.correlation_id == room.as_str()
            && label.virtual_path == format!("/rooms/{}", room.as_str());
        if !of_this_room || label.sequence.as_bytes() != self.id {
            return None;
        }
        let source_sequence = label.source_sequence.as_str().map(parse_canonical_u64);
        Some(Row {
            sequence: parse_canonical_u64(&label.sequence).ok()?,
            event_type: label.event_type,
            sent_at: label
                .timestamp
                .as_str()
                .and_then(|time| DateTime::parse_from_rfc3339(time).ok())
                .map(|time| time.to_utc()),
            producer: label
                .source_id
                .as_str()
                .map(str::to_owned)
                .zip(source_sequence.and_then(Result::ok)),
            content,
        })
    }
}

/// A row of this room's ledger.
pub(super) struct Row {
    pub(super) sequence: u64,
    pub(super) event_type: String,
    /// None when the row does not say it in a way that is a time.
    pub(super) sent_at: Option<DateTime<Utc>>,
    /// The source that the row names and its number there.
    pub(super) producer: Option<(String, u64)>,
    pub(super) content: Result<WireLedgerRow, Damage>,
}

/// Why a message cannot be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Damage {
    TooLarge,
    Unreadable,
}

impl fmt::Display for Damage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "it is larger than {} KB", EVENT_LIMIT / 1024),
            Self::Unreadable => write!(f, "it cannot be read"),
        }
    }
}

/// What a row says about itself, whatever became of the message in it.
#[derive(Deserialize)]
struct Label {
    sequence: String,
    event_type: String,
    correlation_id: String,
    virtual_path: String,
    #[serde(default)]
    timestamp: Value,
    #[serde(default)]
    source_id: Value,
    #[serde(default)]
    source_sequence: Value,
}

enum Data {
    Whole(Vec<u8>),
    TooLarge(Outline),
}

impl Default for Data {
    fn default() -> Self {
        Self::Whole(Vec::new())
    }
}

impl Data {
    fn push(&mut self, byte: u8) {
        match self {
            Self::Whole(data) if data.len() < EVENT_LIMIT => data.push(byte),
            Self::Whole(data) => {
                let mut outline = Outline::default();
                data.iter().for_each(|byte| outline.push(*byte));
                outline.push(byte);
                *self = Self::TooLarge(outline);
            }
            Self::TooLarge(outline) => outline.push(byte),
        }
    }

    fn is_empty(&self) -> bool {
        matches!(self, Self::Whole(data) if data.is_empty())
    }
}

/// The outermost object of a JSON text, with `null` for each object and list in it.
/// So the names and numbers of a row are found when the message inside is damaged,
/// and a message is never kept for them.
#[derive(Default)]
struct Outline {
    kept: Vec<u8>,
    depth: usize,
    in_string: bool,
    escaped: bool,
}

impl Outline {
    fn of(text: &[u8]) -> Vec<u8> {
        let mut outline = Self::default();
        text.iter().for_each(|byte| outline.push(*byte));
        outline.end()
    }

    fn push(&mut self, byte: u8) {
        let depth = self.depth;
        if self.in_string {
            match byte {
                _ if self.escaped => self.escaped = false,
                b'\\' => self.escaped = true,
                b'"' => self.in_string = false,
                _ => {}
            }
        } else {
            match byte {
                b'"' => self.in_string = true,
                b'{' | b'[' => {
                    self.depth += 1;
                    if depth == 1 {
                        self.kept.extend(b"null");
                        return;
                    }
                }
                b'}' | b']' => self.depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        // `null` can take more room than what it stands for, never twice as much.
        if depth <= 1 && self.kept.len() < 2 * EVENT_LIMIT {
            self.kept.push(byte);
        }
    }

    /// The text up to here. An object that was cut off inside a message is closed.
    fn end(&self) -> Vec<u8> {
        let mut text = self.kept.clone();
        if self.depth > 1 || (self.depth == 1 && !self.in_string) {
            text.push(b'}');
        }
        text
    }
}

/// A chat message that can be shown.
pub(super) struct IncomingMessage {
    pub(super) sequence: u64,
    pub(super) ledger_event_id: String,
    pub(super) source_id: String,
    pub(super) source_sequence: u64,
    pub(super) origin_principal_id: String,
    pub(super) payload: MessagePayload,
}

impl IncomingMessage {
    pub(super) fn read(row: WireLedgerRow) -> Result<Self, Damage> {
        let message = Self::fields(row).ok_or(Damage::Unreadable)?;
        let payload = &message.payload;
        let mut mentions = std::collections::HashSet::new();
        let valid = [
            &message.ledger_event_id,
            &message.source_id,
            &message.origin_principal_id,
            &payload.client_event_id,
            &payload.author_member_id,
        ]
        .into_iter()
        .chain(&payload.mention_member_ids)
        .all(|id| !id.is_empty())
            && payload
                .mention_member_ids
                .iter()
                .all(|id| mentions.insert(id));
        valid.then_some(message).ok_or(Damage::Unreadable)
    }

    fn fields(row: WireLedgerRow) -> Option<Self> {
        let payload: MessagePayload = serde_json::from_value(row.payload).ok()?;
        if row.actor_member_id? != payload.author_member_id {
            return None;
        }
        Some(Self {
            sequence: parse_canonical_u64(&row.sequence).ok()?,
            ledger_event_id: row.id,
            source_id: row.source_id?,
            source_sequence: parse_canonical_u64(&row.source_sequence?).ok()?,
            origin_principal_id: row.actor_id?,
            payload,
        })
    }
}

#[cfg(test)]
mod tests;
