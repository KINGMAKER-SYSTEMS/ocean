//! `LiveKitTokenConfig::from_env` reads process env, so this lives in its own
//! test binary (own process) with a single sequential test. Placeholder values
//! only; no network.

use ocean_call::token::LiveKitTokenConfig;

const VARS: [&str; 3] = ["LIVEKIT_URL", "LIVEKIT_API_KEY", "LIVEKIT_API_SECRET"];

#[test]
fn from_env_names_first_missing_var_and_applies_validate() {
    for v in VARS {
        std::env::remove_var(v);
    }

    let err = LiveKitTokenConfig::from_env().unwrap_err();
    assert!(err.contains("LIVEKIT_URL not set"), "{err}");

    std::env::set_var("LIVEKIT_URL", "wss://example.livekit.cloud");
    let err = LiveKitTokenConfig::from_env().unwrap_err();
    assert!(err.contains("LIVEKIT_API_KEY"), "{err}");

    std::env::set_var("LIVEKIT_API_KEY", "fake-key");
    let err = LiveKitTokenConfig::from_env().unwrap_err();
    assert!(err.contains("LIVEKIT_API_SECRET"), "{err}");

    std::env::set_var("LIVEKIT_API_SECRET", "fake-secret");
    std::env::set_var("LIVEKIT_URL", "ftp://x");
    let err = LiveKitTokenConfig::from_env().unwrap_err();
    assert!(err.contains("http(s)/wss"), "{err}");

    std::env::set_var("LIVEKIT_URL", "wss://example.livekit.cloud");
    let cfg = LiveKitTokenConfig::from_env().expect("valid env yields Ok");
    assert_eq!(cfg.url, "wss://example.livekit.cloud");
    assert_eq!(cfg.api_key, "fake-key");
    assert_eq!(cfg.api_secret, "fake-secret");

    for v in VARS {
        std::env::remove_var(v);
    }
}
