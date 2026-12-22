//! Computer-control parts for Ocean OS, copied from Freefall (MIT; see `NOTICE`).
//!
//! It reads the lines a model writes, such as `click 10 20`, `type "hi"` or
//! `press cmd+t`, and refuses the ones it does not understand. It says which of
//! them are never allowed and which a person must confirm, and it hides keys
//! and tokens in text. `core` runs what is left on a screen, and `tools` offers
//! that to an agent.
//!
//! Nothing in Ocean calls this crate yet, and the only screen it has is a fake
//! one: it cannot move a real mouse, press a key or see a window.

pub mod clock;
pub mod core;
pub mod gate;
pub mod instant;
pub mod lines;
pub mod pycompat;
pub mod redact;
pub mod tools;
