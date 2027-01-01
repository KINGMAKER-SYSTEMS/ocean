//! Single owner of the live-event buffer held while a snapshot is in flight.
//!
//! Two overlapping snapshot fetches (Refresh clicked twice, or Refresh during
//! a resync) must not share one buffer: the second would discard what the
//! first held, and the first would take what the second was collecting. The
//! buffer belongs to the fetch that began it, and only that fetch releases it.

use std::collections::VecDeque;

use crate::observatory::domain::EventEnvelope;

/// The most live events held during one snapshot fetch. The stream is not
/// paused, so a daemon that is far ahead of the snapshot can deliver more;
/// the oldest are dropped and the next event then reads as a real gap, which
/// asks for the snapshot that resolves it.
pub const MAX_BUFFERED_EVENTS: usize = 512;

/// Proof that a fetch began the buffer it wants to release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token(u64);

#[derive(Debug, Default)]
pub struct SnapshotBuffer {
    next: u64,
    owned: Option<(Token, VecDeque<EventEnvelope>)>,
}

impl SnapshotBuffer {
    /// Start buffering for one fetch. `None` while another fetch owns it.
    pub fn begin(&mut self) -> Option<Token> {
        if self.owned.is_some() {
            return None;
        }
        self.next = self.next.wrapping_add(1);
        let token = Token(self.next);
        self.owned = Some((token, VecDeque::new()));
        Some(token)
    }

    /// Hold `event` for the owning fetch. `false` when nothing is buffering,
    /// so the caller applies the event live.
    pub fn push(&mut self, event: EventEnvelope) -> bool {
        let Some((_, events)) = self.owned.as_mut() else {
            return false;
        };
        // Bounded: the oldest go first, and the cursor left behind still fits
        // the replay.
        if events.len() >= MAX_BUFFERED_EVENTS {
            events.pop_front();
        }
        events.push_back(event);
        true
    }

    /// Release the buffer to the fetch that began it. Any other token gets
    /// `None` and leaves the buffer alone.
    pub fn take(&mut self, token: Token) -> Option<VecDeque<EventEnvelope>> {
        match self.owned {
            Some((owner, _)) if owner == token => self.owned.take().map(|(_, events)| events),
            _ => None,
        }
    }

    pub fn is_active(&self) -> bool {
        self.owned.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::{SnapshotBuffer, MAX_BUFFERED_EVENTS};
    use crate::observatory::domain::{
        Correlation, EventEnvelope, EventKind, EventPayload, ExecutionPhase, Producer, Topology,
        TruthProvenance,
    };

    fn event(cursor: u64) -> EventEnvelope {
        EventEnvelope {
            schema_version: 1,
            cursor: cursor.to_string(),
            event_id: format!("event-{cursor}"),
            observatory_id: "obs".into(),
            daemon_instance_id: "boot".into(),
            occurred_at: cursor.to_string(),
            recorded_at: cursor.to_string(),
            kind: EventKind::ExecutionAdmitted,
            truth: TruthProvenance::HostObserved,
            producer: Producer::default(),
            topology: Topology::default(),
            correlation: Correlation::default(),
            payload: EventPayload::ExecutionAdmitted {
                phase: ExecutionPhase::Admitted,
                labels: Vec::new(),
            },
        }
    }

    #[test]
    fn push_without_a_fetch_is_applied_live() {
        let mut buffer = SnapshotBuffer::default();
        assert!(!buffer.push(event(1)));
    }

    #[test]
    fn a_second_begin_is_refused_and_keeps_the_first_buffer() {
        let mut buffer = SnapshotBuffer::default();
        let first = buffer.begin().expect("first fetch owns the buffer");
        assert!(buffer.push(event(1)));
        assert!(buffer.begin().is_none());
        assert!(buffer.push(event(2)));
        let held = buffer.take(first).expect("owner takes");
        assert_eq!(held.len(), 2);
        assert!(!buffer.is_active());
    }

    #[test]
    fn only_the_owner_releases_the_buffer() {
        let mut buffer = SnapshotBuffer::default();
        let first = buffer.begin().unwrap();
        assert!(buffer.take(first).is_some());
        let second = buffer.begin().unwrap();
        // A stale token from the finished fetch cannot take the new buffer.
        assert!(buffer.take(first).is_none());
        assert!(buffer.is_active());
        assert!(buffer.take(second).is_some());
    }

    #[test]
    fn the_buffer_is_bounded_and_drops_the_oldest() {
        let mut buffer = SnapshotBuffer::default();
        let token = buffer.begin().unwrap();
        for cursor in 1..=(MAX_BUFFERED_EVENTS as u64 + 3) {
            buffer.push(event(cursor));
        }
        let held = buffer.take(token).unwrap();
        assert_eq!(held.len(), MAX_BUFFERED_EVENTS);
        assert_eq!(held.front().unwrap().cursor, "4");
    }
}
