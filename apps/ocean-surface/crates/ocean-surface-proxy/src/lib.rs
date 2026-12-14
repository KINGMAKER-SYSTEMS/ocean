//! Library entry point exposing the production Surface proxy router for
//! cross-layer contract tests.

#[allow(dead_code)]
#[path = "main.rs"]
mod proxy_app;

pub use proxy_app::build_contract_test_app;
