//! Spoken notice for a long provider wait on the voice path.
//!
//! The daemon reports a wait when it starts and again every 15 seconds. Voice
//! says one short line per turn once a wait passes [`WAIT_NOTICE_GRACE_S`] and
//! the turn has produced no assistant text yet. Shorter waits stay silent, and
//! later reports for the same turn never repeat the line.

use crate::model::{Block, Role, Turn};

/// Seconds a provider wait must run before voice says anything about it. The
/// daemon reports waits every 15 seconds, so the notice lands on the first
/// report at or past this mark.
pub(crate) const WAIT_NOTICE_GRACE_S: u64 = 15;

/// The one line spoken per turn once a wait passes the grace period.
pub(crate) const WAIT_NOTICE_LINE: &str = "Still waiting on the model.";

/// The phase of a turn that waits for the disk with its folder, and what is spoken then.
pub(crate) const FOLDER_PHASE: &str = "folder";
const FOLDER_NOTICE_LINE: &str = "The disk with this folder does not answer.";
/// The phase that ends such a wait.
pub(crate) const OVER_PHASE: &str = "over";

/// Whether the turn `turn_id` has produced any non-blank assistant text yet.
pub(crate) fn turn_has_text(turns: &[Turn], turn_id: &str) -> bool {
    turns.iter().any(|turn| {
        turn.role == Role::Assistant
            && turn.turn_id.as_deref() == Some(turn_id)
            && turn
                .blocks
                .iter()
                .any(|block| matches!(block, Block::Text(text) if !text.trim().is_empty()))
    })
}

/// Which turn has already had its wait notice spoken.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct WaitNotice {
    noticed_turn: Option<String>,
}

impl WaitNotice {
    /// Decide what to speak for one `provider_waiting` report. Returns the next
    /// state and the line to speak, if any. The line is spoken only when the
    /// wait has reached the grace period, the turn has no text yet, and this
    /// turn has not been noticed before.
    pub(crate) fn on_wait(
        &self,
        turn_id: &str,
        phase: &str,
        elapsed_s: u64,
        turn_has_text: bool,
    ) -> (Self, Option<&'static str>) {
        let speak = phase != OVER_PHASE
            && elapsed_s >= WAIT_NOTICE_GRACE_S
            && !turn_has_text
            && self.noticed_turn.as_deref() != Some(turn_id);
        if speak {
            let next = Self {
                noticed_turn: Some(turn_id.to_string()),
            };
            let line = match phase {
                FOLDER_PHASE => FOLDER_NOTICE_LINE,
                _ => WAIT_NOTICE_LINE,
            };
            (next, Some(line))
        } else {
            (self.clone(), None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Turn as ModelTurn;

    fn assistant(turn_id: &str, blocks: Vec<Block>) -> ModelTurn {
        ModelTurn {
            turn_id: Some(turn_id.into()),
            role: Role::Assistant,
            blocks,
        }
    }

    /// Feed a sequence of reports for one turn and collect what was spoken.
    fn run(reports: &[u64]) -> Vec<Option<&'static str>> {
        let mut state = WaitNotice::default();
        reports
            .iter()
            .map(|&elapsed| {
                let (next, line) = state.on_wait("t1", "gate", elapsed, false);
                state = next;
                line
            })
            .collect()
    }

    #[test]
    fn a_wait_shorter_than_the_grace_period_is_silent() {
        let spoken = run(&[0, 5, WAIT_NOTICE_GRACE_S - 1]);
        assert!(spoken.iter().all(|line| line.is_none()));
    }

    #[test]
    fn a_longer_wait_plays_exactly_one_notice() {
        let spoken = run(&[0, 15, 30, 45, 60]);
        let plays: Vec<_> = spoken.iter().flatten().collect();
        assert_eq!(plays, vec![&WAIT_NOTICE_LINE]);
        assert_eq!(spoken[1], Some(WAIT_NOTICE_LINE));
    }

    #[test]
    fn a_turn_with_text_already_arrived_stays_silent() {
        let (_, line) = WaitNotice::default().on_wait("t1", "gate", 60, true);
        assert_eq!(line, None);
    }

    #[test]
    fn a_wait_that_is_over_is_silent() {
        let (state, line) = WaitNotice::default().on_wait("t1", "over", 60, false);
        assert_eq!((state, line), (WaitNotice::default(), None));
    }

    #[test]
    fn a_new_turn_gets_its_own_notice() {
        let (after_t1, first) = WaitNotice::default().on_wait("t1", "gate", 20, false);
        let (_, second) = after_t1.on_wait("t2", "folder", 20, false);
        assert_eq!(first, Some(WAIT_NOTICE_LINE));
        assert_eq!(second, Some(FOLDER_NOTICE_LINE));
    }

    #[test]
    fn turn_has_text_ignores_blank_text_and_other_turns() {
        let turns = vec![
            assistant("t1", vec![Block::Text("   ".into())]),
            assistant("t2", vec![Block::Text("hello".into())]),
        ];
        assert!(!turn_has_text(&turns, "t1"));
        assert!(turn_has_text(&turns, "t2"));
        assert!(!turn_has_text(&turns, "t3"));
    }
}
