//! `resolve_provider_config_from_env` reads the real process environment, so
//! this file is its own test process and runs its cases sequentially in a
//! single `#[test]` (env mutation is process-global).

use ocean_providers::{
    resolve_provider_config, resolve_provider_config_from_env, CredentialSource,
    ProviderConfigError, ProviderEnv, ProviderId,
};

const FAKE_KEY: &str = "test-key";

/// Drop every Ocean/provider variable the developer's shell may carry, then
/// point all credential locations at the tempdir.
fn isolate(dir: &std::path::Path) {
    for (name, _) in std::env::vars() {
        let ambient = name.starts_with("OCEAN_")
            || name.ends_with("_API_KEY")
            || name.ends_with("_ACCESS_TOKEN");
        if ambient {
            std::env::remove_var(name);
        }
    }
    std::env::set_var("HOME", dir);
    std::env::set_var("USERPROFILE", dir);
    std::env::set_var("XDG_CONFIG_HOME", dir.join("xdg"));
    std::env::set_var("OCEAN_AUTH_FILE", dir.join("auth.json"));
    std::env::set_var("OCEAN_CODEX_AUTH_FILE", dir.join("codex-auth.json"));
}

#[test]
fn resolve_provider_config_from_env_reads_process_env() {
    let dir = tempfile::tempdir().unwrap();
    isolate(dir.path());

    // Env API key for the selected provider.
    std::env::set_var("OCEAN_MODEL", "deepseek-flash");
    std::env::set_var("OCEAN_DEEPSEEK_API_KEY", FAKE_KEY);
    let config = resolve_provider_config_from_env().expect("deepseek resolves");
    assert_eq!(config.selection.provider, ProviderId::DeepSeek);
    assert_eq!(config.selection.model, "deepseek-flash");
    let credential = config.credential.as_ref().expect("credential from env");
    assert_eq!(credential.secret.expose(), FAKE_KEY);
    assert_eq!(
        credential.source,
        CredentialSource::Env {
            name: "OCEAN_DEEPSEEK_API_KEY".into()
        }
    );
    assert_eq!(
        config,
        resolve_provider_config(&ProviderEnv::from_process()).unwrap()
    );

    // OCEAN_AUTH_FILE is honoured when no env key is present.
    std::env::remove_var("OCEAN_DEEPSEEK_API_KEY");
    let auth_path = dir.path().join("auth.json");
    std::fs::write(
        &auth_path,
        format!(r#"{{"providers":{{"deepseek":{{"api_key":"{FAKE_KEY}"}}}}}}"#),
    )
    .unwrap();
    let config = resolve_provider_config_from_env().expect("auth-file deepseek resolves");
    assert_eq!(config.selection.provider, ProviderId::DeepSeek);
    let credential = config
        .credential
        .as_ref()
        .expect("credential from auth file");
    assert_eq!(credential.secret.expose(), FAKE_KEY);
    assert_eq!(
        credential.source,
        CredentialSource::OceanAuthFile {
            path: auth_path.display().to_string()
        }
    );
    assert_eq!(
        config,
        resolve_provider_config(&ProviderEnv::from_process()).unwrap()
    );

    // An unknown model selection is an error, not a silent default.
    std::env::set_var("OCEAN_MODEL", "no-such-provider-model");
    let err = resolve_provider_config_from_env().expect_err("unknown model is rejected");
    assert!(
        matches!(err, ProviderConfigError::UnknownModel { ref model } if model == "no-such-provider-model"),
        "unexpected error: {err:?}"
    );
    assert_eq!(
        err,
        resolve_provider_config(&ProviderEnv::from_process()).unwrap_err()
    );
}
