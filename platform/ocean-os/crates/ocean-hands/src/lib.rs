//! Computer-control parts for Ocean OS, copied from Freefall (MIT; see `NOTICE`).
//!
//! Nothing in Ocean calls this crate yet, and it cannot move a mouse, press a
//! key or look at a screen. It reads the lines a model writes, such as
//! `click 10 20`, `type "hi"` or `press cmd+t`, and refuses the ones it does
//! not understand. It says which of them are never allowed and which a person
//! must confirm, and it hides keys and tokens in text.

pub mod gate;
pub mod instant;
pub mod lines;
pub mod pycompat;
pub mod redact;
