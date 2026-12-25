//! What Ocean reads from source code with tree-sitter: what a file defines
//! ([`definitions`]), its [`outline`], and the places that a query selects
//! ([`query_targets`]).
//!
//! The languages and the way to pick a grammar are adapted from oh-my-pi's
//! `crates/pi-ast` by can1357 (<https://github.com/can1357/oh-my-pi>), MIT licensed.

mod definitions;
mod lang;
mod outline;
mod query;

pub use definitions::{definitions, shapes, Definition, Definitions};
pub use lang::Lang;
pub use outline::{fit_outline, outline, OutlineLine};
pub use query::{query_targets, syntax_error, validate_syntax};
