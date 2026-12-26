//! Which chat began a network capture, so that the capture ends some time after the last
//! turn of that chat. A private browser is closed then anyway; the shared one goes on.

use std::sync::{Mutex, MutexGuard, PoisonError};

use tokio::time::{Duration, Instant};

pub(super) struct Captures<C>(Mutex<Vec<Begun<C>>>);

struct Begun<C> {
    chat: Option<String>,
    /// None while a turn of the chat runs.
    turn_ended: Option<Instant>,
    capture: C,
}

impl<C> Default for Captures<C> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<C> Captures<C> {
    fn all(&self) -> MutexGuard<'_, Vec<Begun<C>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Nobody hears when a turn without a chat ends, so it counts as over at once.
    pub(super) fn begun(&self, chat: Option<&str>, capture: C) {
        self.all().push(Begun {
            chat: chat.map(str::to_owned),
            turn_ended: chat.is_none().then(Instant::now),
            capture,
        });
    }

    pub(super) fn turn_started(&self, chat: &str) {
        self.set_turn_ended(chat, None);
    }

    pub(super) fn turn_finished(&self, chat: &str) {
        self.set_turn_ended(chat, Some(Instant::now()));
    }

    fn set_turn_ended(&self, chat: &str, at: Option<Instant>) {
        let mut all = self.all();
        let own = all
            .iter_mut()
            .filter(|begun| begun.chat.as_deref() == Some(chat));
        own.for_each(|begun| begun.turn_ended = at);
    }

    /// Those whose chat has not worked for so long. The caller stops them.
    pub(super) fn take_left(&self, rest: Duration) -> Vec<C> {
        let is_left = |begun: &mut Begun<C>| {
            let ended = begun.turn_ended;
            ended.is_some_and(|ended| ended.elapsed() >= rest)
        };
        let mut all = self.all();
        let left = all.extract_if(.., is_left);
        left.map(|begun| begun.capture).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_capture_is_left_when_its_chat_has_not_worked_for_a_while() {
        const REST: Duration = Duration::from_secs(300);
        let captures = Captures::default();
        captures.begun(Some("a"), "of a");
        captures.begun(Some("b"), "of b");
        captures.begun(None, "of nobody");
        captures.turn_finished("a");
        tokio::time::advance(REST / 2).await;
        assert!(captures.take_left(REST).is_empty());

        captures.turn_started("a");
        tokio::time::advance(REST).await;
        // The chats still work.
        assert_eq!(captures.take_left(REST), ["of nobody"]);

        captures.turn_finished("a");
        captures.turn_finished("b");
        tokio::time::advance(REST / 2).await;
        captures.turn_finished("b");
        tokio::time::advance(REST / 2).await;
        assert_eq!(captures.take_left(REST), ["of a"]);
        tokio::time::advance(REST / 2).await;
        assert_eq!(captures.take_left(REST), ["of b"]);
        assert!(captures.take_left(Duration::ZERO).is_empty());
    }
}
