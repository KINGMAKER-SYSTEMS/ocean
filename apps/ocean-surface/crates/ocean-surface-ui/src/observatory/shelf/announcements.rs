//! One assertive announcement per second, independent of shelf row rendering.

use std::collections::HashSet;

use gloo_timers::callback::Timeout;
use leptos::prelude::*;
use send_wrapper::SendWrapper;

use super::AttentionShelf;
use crate::observatory::domain::{short_id, AttentionItem, ObservatoryState};

const INTERVAL_MS: f64 = 1000.0;
type ItemKey = (String, String);

#[derive(Default)]
struct AnnouncementQueue {
    seen: HashSet<ItemKey>,
    pending: Vec<ItemKey>,
    next_at: f64,
}

#[derive(Debug, PartialEq)]
enum Announcement {
    Idle,
    Wait(u32),
    Alert(Vec<ItemKey>),
}

fn key(item: &AttentionItem) -> ItemKey {
    (item.execution_id.clone(), item.reason.clone())
}

impl AnnouncementQueue {
    /// Use the shelf's row identity, so refreshing or reordering a row does
    /// not announce it again. Remember active rows even behind `+N more`,
    /// but forget resolved or dismissed conditions so they can be raised anew.
    fn advance(
        &mut self,
        now_ms: f64,
        active: &[AttentionItem],
        visible: &[AttentionItem],
    ) -> Announcement {
        let active: HashSet<_> = active
            .iter()
            .filter(|item| !item.dismissed)
            .map(key)
            .collect();
        self.seen.retain(|key| active.contains(key));
        self.pending.retain(|key| active.contains(key));
        for item in visible {
            let key = key(item);
            if self.seen.insert(key.clone()) {
                self.pending.push(key);
            }
        }

        if self.pending.is_empty() {
            Announcement::Idle
        } else if now_ms < self.next_at {
            Announcement::Wait((self.next_at - now_ms).ceil() as u32)
        } else {
            self.next_at = now_ms + INTERVAL_MS;
            Announcement::Alert(std::mem::take(&mut self.pending))
        }
    }
}

/// Keep the alert region mounted and empty until there's something to say.
/// A cancellable wake-up flushes a queued batch even if no more events arrive.
#[component]
pub(in crate::observatory) fn ShelfAnnouncements(
    state: RwSignal<ObservatoryState>,
    shelf: Memo<AttentionShelf>,
) -> impl IntoView {
    let message = RwSignal::new(None::<String>);
    let wake = RwSignal::new(());
    Effect::new(move |previous: Option<AnnouncementQueue>| {
        wake.track();
        let mut queue = previous.unwrap_or_default();
        let Some(clock) = web_sys::window().and_then(|window| window.performance()) else {
            return queue;
        };
        let next = state.with(|state| {
            shelf.with(|shelf| queue.advance(clock.now(), &state.attention, &shelf.visible))
        });
        match next {
            Announcement::Idle => {}
            Announcement::Wait(delay) => {
                let timer = SendWrapper::new(Timeout::new(delay, move || wake.set(())));
                on_cleanup(move || drop(timer));
            }
            Announcement::Alert(items) => {
                let labels = items
                    .into_iter()
                    .map(|(id, reason)| format!("{} ({})", reason.replace('_', " "), short_id(&id)))
                    .collect::<Vec<_>>()
                    .join("; ");
                message.set(Some(format!("Needs attention: {labels}")));
            }
        }
        queue
    });
    view! {
        <div class="ocean-floor__attention-alert" role="alert" aria-atomic="true">
            {move || message.get().map(|text| view! { <span>{text}</span> })}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::observatory::domain::AttentionPriority;

    fn item(id: &str) -> AttentionItem {
        AttentionItem {
            execution_id: id.into(),
            reason: "permission_waiting".into(),
            priority: AttentionPriority::High,
            occurred_at: String::new(),
            dismissed: false,
            interrupted: false,
        }
    }

    #[test]
    fn only_first_appearance_is_announced_even_after_leaving_the_window() {
        let mut queue = AnnouncementQueue::default();
        let mut items = [item("a")];
        assert_eq!(queue.advance(0.0, &[], &[]), Announcement::Idle);
        assert_eq!(
            queue.advance(10.0, &items, &items),
            Announcement::Alert(vec![key(&items[0])])
        );
        items[0].occurred_at = "later".into();
        assert_eq!(queue.advance(1010.0, &items, &items), Announcement::Idle);
        assert_eq!(queue.advance(1020.0, &items, &[]), Announcement::Idle);
        assert_eq!(queue.advance(1030.0, &items, &items), Announcement::Idle);
        items[0].dismissed = true;
        assert_eq!(queue.advance(1040.0, &items, &[]), Announcement::Idle);
        items[0].dismissed = false;
        assert_eq!(
            queue.advance(1050.0, &items, &items),
            Announcement::Alert(vec![key(&items[0])])
        );
    }

    #[test]
    fn batches_new_rows_until_a_full_second_after_the_last_alert() {
        let mut queue = AnnouncementQueue::default();
        let items = [item("a"), item("b"), item("c")];
        assert_eq!(
            queue.advance(10.0, &items[..1], &items[..1]),
            Announcement::Alert(vec![key(&items[0])])
        );
        assert_eq!(
            queue.advance(500.0, &items[..2], &items[..2]),
            Announcement::Wait(510)
        );
        assert_eq!(queue.advance(1009.5, &items, &items), Announcement::Wait(1));
        assert_eq!(
            queue.advance(1010.0, &items, &items),
            Announcement::Alert(vec![key(&items[1]), key(&items[2])])
        );
        assert_eq!(queue.advance(2010.0, &items, &items), Announcement::Idle);
    }
}
