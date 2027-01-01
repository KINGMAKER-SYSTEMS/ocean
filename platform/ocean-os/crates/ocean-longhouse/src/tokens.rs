//! Per-topic token accounting: what the provider reported for each worker call.
//!
//! A call that reported no usage (all zero, or no answer at all) adds nothing and
//! is not counted; nothing here estimates tokens.

use std::sync::atomic::{AtomicU64, Ordering};

use ocean_agent_sdk::TopicTokens;
use ocean_protocol::Usage;

/// One worker answer and the usage the provider reported for it, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    /// Empty when the model answered without text but the provider reported usage.
    pub text: String,
    /// `(input, output)` tokens as reported; `None` when the provider said nothing.
    pub reported: Option<(u64, u64)>,
}

impl Asked {
    /// An answer with no reported usage.
    pub fn unmetered(text: String) -> Self {
        Self {
            text,
            reported: None,
        }
    }
}

/// The usage worth counting: `None` when the provider reported no tokens.
pub fn reported_usage(usage: &Usage) -> Option<(u64, u64)> {
    (usage.input.saturating_add(usage.output) > 0).then_some((usage.input, usage.output))
}

/// Running total for one topic; shared by the calls of a round that run together.
#[derive(Debug, Default)]
pub struct TokenTally {
    input: AtomicU64,
    output: AtomicU64,
    calls: AtomicU64,
}

impl TokenTally {
    /// Add one answer's reported usage; an answer without any adds nothing.
    pub fn add(&self, reported: Option<(u64, u64)>) {
        if let Some((input, output)) = reported {
            self.input.fetch_add(input, Ordering::Relaxed);
            self.output.fetch_add(output, Ordering::Relaxed);
            self.calls.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn total(&self) -> TopicTokens {
        TopicTokens {
            input: self.input.load(Ordering::Relaxed),
            output: self.output.load(Ordering::Relaxed),
            calls: self.calls.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_calls_that_reported_usage_are_counted() {
        let tally = TokenTally::default();
        tally.add(Some((10, 3)));
        tally.add(None);
        tally.add(Some((5, 1)));
        assert_eq!(
            tally.total(),
            TopicTokens {
                input: 15,
                output: 4,
                calls: 2
            }
        );
        assert_eq!(reported_usage(&Usage::default()), None);
        let usage = Usage {
            input: 7,
            output: 2,
            ..Usage::default()
        };
        assert_eq!(reported_usage(&usage), Some((7, 2)));
    }
}
