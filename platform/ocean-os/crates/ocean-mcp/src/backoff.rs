//! The pause before Ocean turns to a server again.

use std::time::Duration;

const FIRST: Duration = Duration::from_secs(1);
const LONGEST: Duration = Duration::from_secs(300);
/// A connection that held this long was a good one.
const STEADY: Duration = Duration::from_secs(30);

/// One second, doubling to five minutes, and from the start again after a
/// connection that held for a while.
pub(crate) struct Backoff(Duration);

impl Default for Backoff {
    fn default() -> Self {
        Self(FIRST)
    }
}

impl Backoff {
    /// The next pause, after a connection that held for `held`.
    pub(crate) fn next(&mut self, held: Duration) -> Duration {
        if held >= STEADY {
            self.0 = FIRST;
        }
        let pause = self.0;
        self.0 = (pause * 2).min(LONGEST);
        pause
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_double_to_five_minutes_and_start_over_after_a_steady_connection() {
        let mut backoff = Backoff::default();
        let pauses: Vec<_> = (0..11)
            .map(|_| backoff.next(Duration::ZERO).as_secs())
            .collect();
        assert_eq!(pauses, [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300]);
        // Up for a moment only: the server is still in trouble.
        assert_eq!(backoff.next(Duration::from_secs(5)).as_secs(), 300);
        assert_eq!(backoff.next(STEADY).as_secs(), 1);
        assert_eq!(backoff.next(Duration::ZERO).as_secs(), 2);
    }
}
