//! The runner's end of a thread that watches the user's own input, for
//! `Hands::set_user_monitor`. The watching itself is each system's own.

use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::Instant;

use crate::core::safety::{UserEvent, UserEventKind};

/// Two Escape presses at the same instant: the core arbiter's "Esc twice",
/// which stops everything.
pub fn stop_events(t: f64) -> [UserEvent; 2] {
    let esc = UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t,
    };
    [esc, esc]
}

/// The runner's end of the monitor thread. A thread that dies (lost X
/// connection) is reported as a stop: the user would
/// otherwise have no way to stop the agent.
#[derive(Debug)]
pub struct ChannelMonitor {
    rx: Receiver<UserEvent>,
    start: Instant,
    dead: bool,
}

impl ChannelMonitor {
    pub fn new() -> (ChannelMonitor, Sender<UserEvent>) {
        let (tx, rx) = channel();
        (
            ChannelMonitor {
                rx,
                start: Instant::now(),
                dead: false,
            },
            tx,
        )
    }

    /// Events since the last call, never blocks.
    pub fn drain(&mut self) -> Vec<UserEvent> {
        let mut out = Vec::new();
        loop {
            match self.rx.try_recv() {
                Ok(e) => out.push(e),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !self.dead {
                        self.dead = true;
                        out.extend(stop_events(self.start.elapsed().as_secs_f64()));
                    }
                    break;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::core::safety::{Decision, InputArbiter};

    fn key(escape: bool, t: f64) -> UserEvent {
        UserEvent {
            kind: UserEventKind::KeyDown { escape },
            tag: 0,
            t,
        }
    }

    fn kills(events: &[UserEvent], arbiter: &mut InputArbiter) -> bool {
        events.iter().any(|e| arbiter.observe(*e, true) == Decision::KillAll)
    }

    #[test]
    fn a_dead_thread_is_esc_twice_to_the_core() {
        let (mut m, tx) = ChannelMonitor::new();
        assert!(m.drain().is_empty());
        tx.send(key(false, 0.1)).unwrap();
        assert_eq!(m.drain(), vec![key(false, 0.1)]);
        // A single real Esc earlier does not change the outcome.
        let mut a = InputArbiter::new();
        assert!(!kills(&[key(true, 99.0)], &mut a));
        drop(tx);
        assert!(kills(&m.drain(), &mut a), "a dead monitor stops everything");
        assert!(m.drain().is_empty(), "reported once");
    }
}
