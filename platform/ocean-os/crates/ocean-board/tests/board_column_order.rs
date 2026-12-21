//! Ordering contract of `Board::column` and `Board::closed`: creation clock
//! first, card id as tie-break, and every `Confirmed` clock before any
//! `Pending` one. Closed cards are absent from `column` and listed by `closed`.

use ocean_board::{project, Board, BoardEvent, CardEnvelope, CardOp, EventClock};

fn body(card_id: &str, op: CardOp) -> String {
    CardEnvelope::new(card_id, op).encode().unwrap()
}

fn create(card_id: &str, column: &str) -> String {
    body(
        card_id,
        CardOp::Create {
            title: format!("title {card_id}"),
            column: column.into(),
        },
    )
}

/// Fold `(clock, body)` pairs, supplied in the given (insertion) order.
fn fold(events: &[(EventClock, String)]) -> Board {
    project(events.iter().map(|(clock, body)| BoardEvent {
        clock: *clock,
        author_id: "nia",
        body,
    }))
}

fn ids(cards: Vec<&ocean_board::Card>) -> Vec<&str> {
    cards.into_iter().map(|card| card.id.as_str()).collect()
}

use EventClock::{Confirmed, Pending};

/// Insertion order deliberately differs from every expected order.
fn board() -> Board {
    fold(&[
        (Confirmed(30), create("c-late", "backlog")),
        (Pending(1), create("p-pending", "backlog")),
        (Confirmed(10), create("b-tie", "backlog")),
        (Confirmed(20), create("x-closed", "backlog")),
        (Confirmed(10), create("a-tie", "backlog")),
        (Confirmed(5), create("z-closed", "backlog")),
        (Pending(2), create("y-closed-pending", "backlog")),
        (Confirmed(15), create("d-other", "doing")),
        (Confirmed(40), body("z-closed", CardOp::Close)),
        (Confirmed(41), body("x-closed", CardOp::Close)),
        (Confirmed(42), body("y-closed-pending", CardOp::Close)),
    ])
}

#[test]
fn column_orders_by_created_at_then_id_with_confirmed_before_pending() {
    let board = board();
    // a-tie/b-tie share Confirmed(10) and fall back to id; c-late (Confirmed 30)
    // still precedes p-pending (Pending 1) because Confirmed < Pending.
    assert_eq!(
        ids(board.column("backlog")),
        ["a-tie", "b-tie", "c-late", "p-pending"]
    );
    assert_eq!(ids(board.column("doing")), ["d-other"]);
}

#[test]
fn column_excludes_closed_cards() {
    let board = board();
    let backlog = ids(board.column("backlog"));
    for closed in ["x-closed", "z-closed", "y-closed-pending"] {
        assert!(!backlog.contains(&closed), "{closed} leaked into column");
    }
}

#[test]
fn closed_lists_only_closed_cards_ordered_by_created_at() {
    let board = board();
    // z-closed (Confirmed 5) precedes x-closed (Confirmed 20) despite id order;
    // the Pending card sorts last.
    assert_eq!(
        ids(board.closed()),
        ["z-closed", "x-closed", "y-closed-pending"]
    );
}

#[test]
fn closed_uses_id_tie_break_on_equal_clocks() {
    let board = fold(&[
        (Confirmed(7), create("m-card", "backlog")),
        (Confirmed(7), create("k-card", "backlog")),
        (Confirmed(8), body("m-card", CardOp::Close)),
        (Confirmed(9), body("k-card", CardOp::Close)),
    ]);
    assert_eq!(ids(board.closed()), ["k-card", "m-card"]);
    assert!(board.column("backlog").is_empty());
}
