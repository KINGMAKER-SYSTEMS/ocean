//! `LonghouseConfig::from_env` and `bearer_token`.
//!
//! Environment variables are process-global, so everything runs in one
//! sequential test in this file's own process.

use std::time::Duration;

use ocean_longhouse::{LonghouseConfig, LonghouseMode};

const VARS: [&str; 4] = [
    "OCEAN_LONGHOUSE_MODE",
    "OCEAN_LONGHOUSE_URL",
    "OCEAN_LONGHOUSE_TOKEN_ENV",
    "OCEAN_LONGHOUSE_TIMEOUT_MS",
];
const TOKEN_VAR: &str = "OCEAN_LONGHOUSE_TEST_FAKE_TOKEN";

fn clear() {
    for var in VARS.into_iter().chain([TOKEN_VAR]) {
        std::env::remove_var(var);
    }
}

#[test]
fn from_env_and_bearer_token() {
    clear();
    let defaults = LonghouseConfig::default();
    assert_eq!(LonghouseConfig::from_env(), defaults);

    // Mode: parsed, trimmed; unknown keeps the default.
    std::env::set_var("OCEAN_LONGHOUSE_MODE", " remote ");
    assert_eq!(LonghouseConfig::from_env().mode, LonghouseMode::Remote);
    std::env::set_var("OCEAN_LONGHOUSE_MODE", "wat");
    assert_eq!(LonghouseConfig::from_env().mode, defaults.mode);

    // URL: trimmed; blank ignored.
    std::env::set_var("OCEAN_LONGHOUSE_MODE", "remote");
    std::env::set_var("OCEAN_LONGHOUSE_URL", "  https://lh.example.com  ");
    assert_eq!(
        LonghouseConfig::from_env().url.as_deref(),
        Some("https://lh.example.com")
    );
    std::env::set_var("OCEAN_LONGHOUSE_URL", "   ");
    assert_eq!(LonghouseConfig::from_env().url, None);

    // Local with no URL gets the default; Remote with no URL stays None.
    std::env::remove_var("OCEAN_LONGHOUSE_URL");
    assert_eq!(LonghouseConfig::from_env().url, None);
    std::env::set_var("OCEAN_LONGHOUSE_MODE", "local");
    let local = LonghouseConfig::from_env();
    assert_eq!(local.mode, LonghouseMode::Local);
    assert_eq!(
        local.url.as_deref(),
        Some(LonghouseConfig::DEFAULT_LOCAL_URL)
    );
    std::env::set_var("OCEAN_LONGHOUSE_URL", "http://example.test:1");
    assert_eq!(
        LonghouseConfig::from_env().url.as_deref(),
        Some("http://example.test:1")
    );

    // Token env name: trimmed, used by bearer_token().
    std::env::set_var("OCEAN_LONGHOUSE_TOKEN_ENV", format!("  {TOKEN_VAR}  "));
    let cfg = LonghouseConfig::from_env();
    assert_eq!(cfg.token_env, TOKEN_VAR);
    assert_eq!(cfg.bearer_token(), None, "unset var");
    std::env::set_var(TOKEN_VAR, "");
    assert_eq!(cfg.bearer_token(), None, "empty var");
    std::env::set_var(TOKEN_VAR, "fake-token-value");
    assert_eq!(cfg.bearer_token().as_deref(), Some("fake-token-value"));
    std::env::set_var("OCEAN_LONGHOUSE_TOKEN_ENV", "   ");
    assert_eq!(LonghouseConfig::from_env().token_env, defaults.token_env);

    // Timeout: trimmed number parsed; garbage keeps the default.
    std::env::set_var("OCEAN_LONGHOUSE_TIMEOUT_MS", " 2500 ");
    assert_eq!(
        LonghouseConfig::from_env().timeout(),
        Duration::from_millis(2500)
    );
    std::env::set_var("OCEAN_LONGHOUSE_TIMEOUT_MS", "abc");
    assert_eq!(LonghouseConfig::from_env().timeout_ms, defaults.timeout_ms);

    clear();
}
