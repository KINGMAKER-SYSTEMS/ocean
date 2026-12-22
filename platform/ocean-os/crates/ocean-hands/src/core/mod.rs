//! Runs checked command lines on a screen, copied from Freefall
//! (`clients/core`) without its connection to a separate brain.
//!
//! [`run::Hands`] looks at the screen, reads the model's lines, puts each one
//! through the safety rules and hands what is left to a [`backend`]. Here
//! that is a fake one; real ones are in `crate::backend`, off by default.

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
