//! Tell the model before its turn runs out of rounds.
//!
//! A turn has a round limit, and its last round runs no tools. A model that does
//! not know how many rounds are left is stopped in the middle of its work, so a
//! runtime note says it twice while there is still time to finish.

/// A turn allowed fewer rounds gets no warning: it would come as the work starts.
const MIN_MAX_TURNS: u32 = 12;
const FIRST_AT: u32 = 10;
const LAST_AT: u32 = 3;

/// The rounds left at which the next warning is due, or zero for none.
pub(crate) struct StepWarnings(u32);

impl StepWarnings {
    pub(crate) fn new(max_turns: u32) -> Self {
        if max_turns < MIN_MAX_TURNS {
            return Self(0);
        }
        Self((max_turns / 4).min(FIRST_AT))
    }

    /// The warning due when `left` more rounds can use tools, counting the one
    /// about to start. Each is given one time; two due at once are given as one.
    pub(crate) fn take_note(&mut self, left: u32) -> Option<String> {
        if left == 0 || left > self.0 {
            return None;
        }
        self.0 = if left > LAST_AT { LAST_AT } else { 0 };
        let plural = if left == 1 { "" } else { "s" };
        Some(format!(
            "{left} more round{plural} with tools in this turn, then tools are switched off and you \
             write the final summary. Finish and save the work in progress now, and do not start \
             anything new."
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rounds left at each warning of a turn whose rounds all use tools.
    fn warned_at(max_turns: u32) -> Vec<u32> {
        let mut warnings = StepWarnings::new(max_turns);
        (0..max_turns)
            .rev()
            .filter(|&left| warnings.take_note(left).is_some())
            .collect()
    }

    #[test]
    fn a_turn_is_warned_twice_near_its_limit() {
        assert_eq!(warned_at(200), [10, 3]);
        assert_eq!(warned_at(40), [10, 3]);
        assert_eq!(warned_at(20), [5, 3]);
        assert_eq!(warned_at(12), [3], "both fall in one round");
        for short in [0, 1, 4, 11] {
            assert_eq!(warned_at(short), [0; 0], "{short} rounds");
        }
    }

    #[test]
    fn a_late_warning_names_the_rounds_that_are_really_left() {
        let mut warnings = StepWarnings::new(40);
        assert!(warnings.take_note(7).unwrap().starts_with("7 more rounds "));
        assert_eq!(warnings.take_note(6), None);
        assert!(warnings.take_note(1).unwrap().starts_with("1 more round "));

        let mut both_due = StepWarnings::new(40);
        assert!(both_due.take_note(2).is_some());
        assert_eq!(both_due.take_note(1), None);
    }
}
