//! The Ocean Floor attention shelf: the first three items in compact mode or
//! ten in wide mode, ordered by priority and recency, plus the count of the rest.
//!
//! The reducer (`reducer::push_attention`) already keeps `state.attention`
//! ordered by priority, then newest `occurred_at` first, and capped at 128
//! entries. This module only picks the shelf window out of that list, so the
//! ordering and the `+N more` aggregate can be checked without a browser.

use leptos::prelude::{on_cleanup, RwSignal, Set};
use send_wrapper::SendWrapper;
use wasm_bindgen::{closure::Closure, JsCast};

use crate::observatory::domain::{AttentionItem, AttentionPriority};

mod announcements;
pub(super) use announcements::ShelfAnnouncements;

/// How many attention items the shelf shows before it aggregates (contract §4.4).
const SHELF_CAPACITY: usize = 10;
const COMPACT_SHELF_CAPACITY: usize = 3;
// Same breakpoint as the compact block in styles/observatory.css.
const COMPACT_QUERY: &str = "(max-width: 760px), (pointer: coarse)";

pub fn compact_mode() -> RwSignal<bool> {
    let query = web_sys::window()
        .and_then(|window| window.match_media(COMPACT_QUERY).ok())
        .flatten();
    let compact = RwSignal::new(query.as_ref().is_some_and(|query| query.matches()));
    if let Some(query) = query {
        let current = query.clone();
        let change = Closure::<dyn Fn()>::new(move || compact.set(current.matches()));
        let _ = query.add_event_listener_with_callback("change", change.as_ref().unchecked_ref());
        let listener = SendWrapper::new((query, change));
        on_cleanup(move || {
            let (query, change) = listener.take();
            let _ = query
                .remove_event_listener_with_callback("change", change.as_ref().unchecked_ref());
        });
    }
    compact
}

/// The row the shelf shows when nothing needs attention (contract §4.5).
pub const EMPTY_SHELF_TEXT: &str =
    "No items need attention. All executions are progressing normally.";

/// The items the shelf shows and how many it hid behind `+N more`. Equality
/// compares the rendered rows (ids, reasons and the hidden count), so a state
/// update that does not change what the shelf shows does not re-render it.
#[derive(Debug, Clone)]
pub struct AttentionShelf {
    pub visible: Vec<AttentionItem>,
    pub hidden: usize,
}

impl PartialEq for AttentionShelf {
    fn eq(&self, other: &Self) -> bool {
        self.hidden == other.hidden
            && self.visible.len() == other.visible.len()
            && self
                .visible
                .iter()
                .zip(other.visible.iter())
                .all(|(left, right)| {
                    left.execution_id == right.execution_id
                        && left.reason == right.reason
                        && left.priority == right.priority
                })
    }
}

impl AttentionShelf {
    /// Whether the shelf has nothing to show, so the empty-state row replaces it.
    pub fn is_empty(&self) -> bool {
        self.visible.is_empty()
    }

    /// The shelf label for the items it does not show, e.g. `+3 more`.
    pub fn more_label(&self) -> Option<String> {
        (self.hidden > 0).then(|| format!("+{} more", self.hidden))
    }
}

/// Orders attention items by priority (critical, high, medium, low, info) and,
/// within one priority, newest `occurred_at` first. Ties fall back on the
/// execution id and the reason so the order is stable.
pub fn shelf_order(items: &[AttentionItem]) -> Vec<AttentionItem> {
    let mut ordered: Vec<AttentionItem> = items.to_vec();
    ordered.sort_by(|left, right| {
        priority_rank(left.priority)
            .cmp(&priority_rank(right.priority))
            .then_with(|| right.occurred_at.cmp(&left.occurred_at))
            .then_with(|| left.execution_id.cmp(&right.execution_id))
            .then_with(|| left.reason.cmp(&right.reason))
    });
    ordered
}

pub fn attention_shelf(items: &[AttentionItem]) -> AttentionShelf {
    shelf_window(items, SHELF_CAPACITY)
}

pub fn compact_attention_shelf(items: &[AttentionItem]) -> AttentionShelf {
    shelf_window(items, COMPACT_SHELF_CAPACITY)
}

/// Picks the first active items in shelf order and counts any active overflow.
fn shelf_window(items: &[AttentionItem], capacity: usize) -> AttentionShelf {
    let ordered = shelf_order(items);
    let visible: Vec<AttentionItem> = ordered
        .iter()
        .filter(|item| !item.dismissed)
        .take(capacity)
        .cloned()
        .collect();
    let shown = visible.len();
    let active = ordered.iter().filter(|item| !item.dismissed).count();
    AttentionShelf {
        visible,
        hidden: active - shown,
    }
}

/// Marks the attention item for `execution_id` and `reason` dismissed so it
/// leaves the shelf and the `+N more` count (contract §4.3). Only the client
/// state changes; the execution is untouched. The item stays in `attention`
/// until the reducer replaces it: an event that raises the same condition
/// again pushes a fresh, undismissed item, so the shelf shows it again.
/// Returns whether an active item matched.
pub fn dismiss_attention(items: &mut [AttentionItem], execution_id: &str, reason: &str) -> bool {
    let mut matched = false;
    for item in items
        .iter_mut()
        .filter(|item| item.execution_id == execution_id && item.reason == reason)
    {
        matched |= !item.dismissed;
        item.dismissed = true;
    }
    matched
}

fn priority_rank(priority: AttentionPriority) -> u8 {
    match priority {
        AttentionPriority::Critical => 0,
        AttentionPriority::High => 1,
        AttentionPriority::Medium => 2,
        AttentionPriority::Low => 3,
        AttentionPriority::Info => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observatory::domain::{
        Correlation, EventEnvelope, EventKind, EventPayload, ExecutionPhase, ObservatoryState,
        Producer, Topology, TruthProvenance,
    };
    use crate::observatory::reducer::apply;

    fn item(id: &str, priority: AttentionPriority, occurred_at: &str) -> AttentionItem {
        AttentionItem {
            execution_id: id.into(),
            priority,
            reason: "permission_waiting".into(),
            occurred_at: occurred_at.into(),
            dismissed: false,
            interrupted: false,
        }
    }

    #[test]
    fn empty_shelf_is_empty() {
        let shelf = attention_shelf(&[]);
        assert!(shelf.visible.is_empty());
        assert_eq!(shelf.hidden, 0);
        assert_eq!(shelf.more_label(), None);
    }

    #[test]
    fn at_most_ten_items_are_shown_and_the_rest_are_counted() {
        let items: Vec<AttentionItem> = (0..13)
            .map(|index| {
                item(
                    &format!("exec-{index}"),
                    AttentionPriority::High,
                    &format!("2026-12-30T00:00:{index:02}Z"),
                )
            })
            .collect();
        let shelf = attention_shelf(&items);
        assert_eq!(shelf.visible.len(), 10);
        assert_eq!(shelf.hidden, 3);
        assert_eq!(shelf.more_label().as_deref(), Some("+3 more"));
    }

    #[test]
    fn shelf_orders_by_priority_then_newest_first() {
        let items = vec![
            item(
                "old-critical",
                AttentionPriority::Critical,
                "2026-07-17T00:00:01Z",
            ),
            item("info", AttentionPriority::Info, "2026-07-17T00:00:59Z"),
            item("new-low", AttentionPriority::Low, "2026-07-17T00:00:50Z"),
            item("new-high", AttentionPriority::High, "2026-07-17T00:00:30Z"),
            item(
                "new-critical",
                AttentionPriority::Critical,
                "2026-07-17T00:00:31Z",
            ),
            item("old-high", AttentionPriority::High, "2026-07-17T00:00:02Z"),
            item(
                "new-medium",
                AttentionPriority::Medium,
                "2026-07-17T00:00:40Z",
            ),
        ];
        let ids: Vec<String> = shelf_order(&items)
            .iter()
            .map(|item| item.execution_id.clone())
            .collect();
        assert_eq!(
            ids,
            vec![
                "new-critical",
                "old-critical",
                "new-high",
                "old-high",
                "new-medium",
                "new-low",
                "info",
            ]
        );
    }

    #[test]
    fn lower_priority_items_are_the_first_hidden() {
        let mut items = vec![item(
            "info",
            AttentionPriority::Info,
            "2026-07-17T00:00:59Z",
        )];
        for index in 0..10 {
            items.push(item(
                &format!("high-{index}"),
                AttentionPriority::High,
                &format!("2026-07-17T00:00:{index:02}Z"),
            ));
        }
        let shelf = attention_shelf(&items);
        assert_eq!(shelf.visible.len(), 10);
        assert!(shelf
            .visible
            .iter()
            .all(|item| item.priority == AttentionPriority::High));
        assert_eq!(shelf.hidden, 1);
        assert_eq!(shelf.more_label().as_deref(), Some("+1 more"));
    }

    #[test]
    fn five_active_items_show_three_in_compact_and_all_five_in_wide() {
        let mut items: Vec<_> = (0..6)
            .map(|index| {
                item(
                    &format!("exec-{index}"),
                    AttentionPriority::High,
                    &format!("2026-07-17T00:00:{index:02}Z"),
                )
            })
            .collect();
        items[5].dismissed = true;

        let compact = compact_attention_shelf(&items);
        let ids: Vec<_> = compact
            .visible
            .iter()
            .map(|item| item.execution_id.as_str())
            .collect();
        assert_eq!(ids, ["exec-4", "exec-3", "exec-2"]);
        assert_eq!(compact.more_label().as_deref(), Some("+2 more"));

        let wide = attention_shelf(&items);
        assert_eq!(wide.visible.len(), 5);
        assert_eq!(wide.more_label(), None);
    }

    #[test]
    fn ten_items_show_no_aggregate() {
        let items: Vec<AttentionItem> = (0..10)
            .map(|index| {
                item(
                    &format!("exec-{index}"),
                    AttentionPriority::High,
                    &format!("2026-07-17T00:00:{index:02}Z"),
                )
            })
            .collect();
        let shelf = attention_shelf(&items);
        assert_eq!(shelf.visible.len(), 10);
        assert_eq!(shelf.hidden, 0);
        assert_eq!(shelf.more_label(), None);
    }

    #[test]
    fn dismissed_items_leave_the_shelf() {
        let mut dismissed = item(
            "dismissed",
            AttentionPriority::Critical,
            "2026-07-17T00:00:59Z",
        );
        dismissed.dismissed = true;
        let shelf = attention_shelf(&[
            dismissed,
            item("kept", AttentionPriority::Low, "2026-07-17T00:00:01Z"),
        ]);
        let ids: Vec<&str> = shelf
            .visible
            .iter()
            .map(|item| item.execution_id.as_str())
            .collect();
        assert_eq!(ids, vec!["kept"]);
        assert_eq!(shelf.hidden, 0);
    }

    #[test]
    fn thirteen_reducer_items_show_ten_and_aggregate_three() {
        let mut state = ObservatoryState::default();
        for step in 0..13 {
            let id = format!("exec-{}", step + 1);
            state = apply(state, admitted(step * 2 + 1, &id));
            state = apply(state, errored(step * 2 + 2, &id));
        }
        assert_eq!(state.attention.len(), 13);
        let shelf = attention_shelf(&state.attention);
        assert_eq!(shelf.visible.len(), SHELF_CAPACITY);
        assert_eq!(shelf.hidden, 3);
        assert_eq!(shelf.more_label().as_deref(), Some("+3 more"));
        let ids: Vec<&str> = shelf
            .visible
            .iter()
            .map(|item| item.execution_id.as_str())
            .collect();
        assert_eq!(ids[0], "exec-13");
        assert_eq!(ids[9], "exec-4");
        assert!(!ids.contains(&"exec-3"));
    }

    #[test]
    fn dismissing_one_of_three_leaves_two_and_a_new_error_shows_it_again() {
        let mut state = ObservatoryState::default();
        for step in 0..3 {
            let id = format!("exec-{}", step + 1);
            state = apply(state, admitted(step * 2 + 1, &id));
            state = apply(state, errored(step * 2 + 2, &id));
        }
        assert_eq!(attention_shelf(&state.attention).visible.len(), 3);

        assert!(dismiss_attention(
            &mut state.attention,
            "exec-2",
            "execution_error"
        ));
        let shelf = attention_shelf(&state.attention);
        let ids: Vec<&str> = shelf
            .visible
            .iter()
            .map(|item| item.execution_id.as_str())
            .collect();
        assert_eq!(ids, vec!["exec-3", "exec-1"]);
        assert_eq!(shelf.hidden, 0);
        // Nothing but the flag changed: the execution is still there.
        assert!(state.nodes.contains_key("exec-2"));
        // A second dismissal of the same item matches nothing.
        assert!(!dismiss_attention(
            &mut state.attention,
            "exec-2",
            "execution_error"
        ));

        // Next contiguous cursor: a jump would also raise a gap item.
        state = apply(state, errored(7, "exec-2"));
        let ids: Vec<String> = attention_shelf(&state.attention)
            .visible
            .iter()
            .map(|item| item.execution_id.clone())
            .collect();
        assert_eq!(ids, vec!["exec-2", "exec-3", "exec-1"]);
    }

    #[test]
    fn dismissing_frees_a_slot_and_lowers_the_more_count() {
        let mut items: Vec<AttentionItem> = (0..12)
            .map(|index| {
                item(
                    &format!("exec-{index}"),
                    AttentionPriority::High,
                    &format!("2026-12-30T00:00:{index:02}Z"),
                )
            })
            .collect();
        assert_eq!(attention_shelf(&items).hidden, 2);
        assert!(dismiss_attention(
            &mut items,
            "exec-11",
            "permission_waiting"
        ));
        let shelf = attention_shelf(&items);
        assert_eq!(shelf.visible.len(), 10);
        assert_eq!(shelf.hidden, 1);
        assert!(!dismiss_attention(
            &mut items,
            "missing",
            "permission_waiting"
        ));
    }

    fn admitted(cursor: u64, id: &str) -> EventEnvelope {
        EventEnvelope {
            schema_version: 1,
            cursor: cursor.to_string(),
            event_id: format!("event-{cursor}"),
            observatory_id: "obs".into(),
            daemon_instance_id: "boot".into(),
            occurred_at: format!("2026-12-30T00:00:{cursor:02}Z"),
            recorded_at: cursor.to_string(),
            kind: EventKind::ExecutionAdmitted,
            truth: TruthProvenance::HostObserved,
            producer: Producer::default(),
            topology: Topology {
                execution_id: id.into(),
                root_execution_id: id.into(),
                ..Default::default()
            },
            correlation: Correlation::default(),
            payload: EventPayload::ExecutionAdmitted {
                phase: ExecutionPhase::Admitted,
                labels: vec![format!("agent {id}")],
            },
        }
    }

    fn errored(cursor: u64, id: &str) -> EventEnvelope {
        EventEnvelope {
            schema_version: 1,
            cursor: cursor.to_string(),
            event_id: format!("event-{cursor}"),
            observatory_id: "obs".into(),
            daemon_instance_id: "boot".into(),
            occurred_at: format!("2026-12-30T00:00:{cursor:02}Z"),
            recorded_at: cursor.to_string(),
            kind: EventKind::ExecutionFinished,
            truth: TruthProvenance::HostObserved,
            producer: Producer::default(),
            topology: Topology {
                execution_id: id.into(),
                root_execution_id: id.into(),
                ..Default::default()
            },
            correlation: Correlation::default(),
            payload: EventPayload::ExecutionFinished {
                phase: ExecutionPhase::Error,
                duration_millis: cursor,
                error_classification: None,
            },
        }
    }
}
