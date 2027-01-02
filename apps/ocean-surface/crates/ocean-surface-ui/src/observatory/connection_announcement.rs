//! Header connection announcements (reducer contract §9.2): one polite region
//! that only hears connection changes, at most one write per second.

use gloo_timers::callback::Timeout;
use leptos::prelude::*;
use send_wrapper::SendWrapper;

use super::adapter::ConnectionState;

const INTERVAL_MS: f64 = 1000.0;

#[derive(Debug, PartialEq)]
enum Announcement {
    /// The latest state has already been announced.
    Idle,
    /// The latest state differs; write it after this many milliseconds.
    Wait(u32),
    Say(&'static str),
}

/// Remembers the last written label and when the region may be written again.
/// The latest state is always compared with what was written, so fast
/// transitions coalesce and a state that settles back is silent.
#[derive(Default)]
struct ConnectionAnnouncer {
    written: Option<&'static str>,
    next_at: f64,
}

impl ConnectionAnnouncer {
    fn advance(&mut self, now_ms: f64, state: ConnectionState) -> Announcement {
        let label = state.label();
        if self.written == Some(label) {
            Announcement::Idle
        } else if self.written.is_some() && now_ms < self.next_at {
            Announcement::Wait((self.next_at - now_ms).ceil() as u32)
        } else {
            self.written = Some(label);
            self.next_at = now_ms + INTERVAL_MS;
            Announcement::Say(label)
        }
    }
}

/// A persistent, initially empty polite region. Only `connection` is read
/// here, so counts and cursor never touch it. The wake-up timer is dropped
/// when the effect reruns or the component unmounts.
#[component]
pub(in crate::observatory) fn ConnectionAnnouncement(
    connection: RwSignal<ConnectionState>,
) -> impl IntoView {
    let message = RwSignal::new(None::<&'static str>);
    let wake = RwSignal::new(());
    Effect::new(move |previous: Option<ConnectionAnnouncer>| {
        wake.track();
        let state = connection.get();
        let mut announcer = previous.unwrap_or_default();
        let Some(clock) = web_sys::window().and_then(|window| window.performance()) else {
            return announcer;
        };
        match announcer.advance(clock.now(), state) {
            Announcement::Idle => {}
            Announcement::Wait(delay) => {
                let timer = SendWrapper::new(Timeout::new(delay, move || wake.set(())));
                on_cleanup(move || drop(timer));
            }
            Announcement::Say(label) => message.set(Some(label)),
        }
        announcer
    });
    view! {
        <div class="ocean-floor__connection-announcement" aria-live="polite" aria-atomic="true">
            {move || message.get().map(|label| view! { <span>{format!("Connection {label}")}</span> })}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ConnectionState::{Live, Offline, Resyncing};

    #[test]
    fn repeated_states_are_silent() {
        let mut announcer = ConnectionAnnouncer::default();
        assert_eq!(announcer.advance(0.0, Live), Announcement::Say("live"));
        assert_eq!(announcer.advance(10.0, Live), Announcement::Idle);
        assert_eq!(announcer.advance(5000.0, Live), Announcement::Idle);
    }

    #[test]
    fn fast_changes_wait_for_a_full_second_after_the_last_write() {
        let mut announcer = ConnectionAnnouncer::default();
        assert_eq!(announcer.advance(100.0, Live), Announcement::Say("live"));
        assert_eq!(announcer.advance(400.0, Resyncing), Announcement::Wait(700));
        assert_eq!(announcer.advance(1099.5, Resyncing), Announcement::Wait(1));
        assert_eq!(
            announcer.advance(1100.0, Resyncing),
            Announcement::Say("resyncing")
        );
        assert_eq!(announcer.advance(1500.0, Offline), Announcement::Wait(600));
    }

    #[test]
    fn a_pending_latest_state_flushes_without_another_transition() {
        let mut announcer = ConnectionAnnouncer::default();
        assert_eq!(announcer.advance(0.0, Live), Announcement::Say("live"));
        assert_eq!(announcer.advance(100.0, Resyncing), Announcement::Wait(900));
        assert_eq!(announcer.advance(200.0, Offline), Announcement::Wait(800));
        // The timer fires with no new transition: only the latest state is said.
        assert_eq!(
            announcer.advance(1000.0, Offline),
            Announcement::Say("offline")
        );
        assert_eq!(announcer.advance(2500.0, Offline), Announcement::Idle);
    }

    #[test]
    fn settling_back_to_the_written_state_cancels_the_pending_write() {
        let mut announcer = ConnectionAnnouncer::default();
        assert_eq!(announcer.advance(0.0, Live), Announcement::Say("live"));
        assert_eq!(announcer.advance(100.0, Resyncing), Announcement::Wait(900));
        assert_eq!(announcer.advance(200.0, Live), Announcement::Idle);
        assert_eq!(announcer.advance(1000.0, Live), Announcement::Idle);
    }
}
