//! Runs checked command lines on a screen, copied from Freefall
//! (`clients/core`) without its connection to a separate brain.
//!
//! [`run::Hands`] looks at the screen, reads the model's lines, puts each one
//! through the safety rules and hands what is left to a [`backend`]. The only
//! backend here is the fake one, so nothing in this crate can move a real
//! mouse or press a real key yet.

pub mod backend;
pub mod consent;
pub mod fakes;
pub mod line;
pub mod plan;
pub mod privacy;
pub mod run;
pub mod safety;
pub mod types;

pub use run::{Config, Hands, Interrupt, Look, Outcome};
pub use types::Mode;
