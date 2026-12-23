//! Computer-control parts for Ocean OS, copied from Freefall (MIT; see `NOTICE`).
//!
//! Nothing in Ocean calls this crate yet, and it cannot move a mouse, press a
//! key or look at a screen. It only reads the lines a model writes, such as
//! `click 10 20`, `type "hi"` or `press cmd+t`, and refuses the ones it does
//! not understand.

pub mod lines;
pub mod pycompat;
