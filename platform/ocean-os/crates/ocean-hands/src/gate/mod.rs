//! Safety rules for computer control, copied from Freefall (`clients/brain/gate`).
//!
//! The rules that need no model: text that must never be typed, key
//! combinations that must always be confirmed, and which commands need a risk
//! check. `tests/gate_parity.rs` holds the answers of Freefall's Python gate
//! for thousands of inputs and requires the same verdict and reason.

pub mod agent;
pub mod deny;
pub mod keys;
#[rustfmt::skip]
pub mod pypatterns;
pub mod rules;
pub mod typed_line;

/// Python's character tables and the pattern translator.
pub use crate::pycompat::{pattern, pyclass};

pub use deny::{deny_text, normalize_for_deny, windows_deny_text};
pub use rules::{Action, Command, Platform, Rules, Verdict};
