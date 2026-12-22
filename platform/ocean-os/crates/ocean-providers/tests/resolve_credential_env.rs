//! Direct coverage for the public credential resolvers. The `from_env` and
//! xAI resolvers read the real process environment, so this file is its own
//! test process and runs the process-env cases sequentially in a single
//! `#[test]` (env mutation is process-global).

use std::collections::BTreeMap;

use ocean_providers::{
    resolve_credential_for_env, resolve_credential_from_env, resolve_xai_api_key, CredentialSource,
    ProviderEnv, ProviderId,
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

fn explicit_env(vars: &[(&str, &str)]) -> ProviderEnv {
    ProviderEnv {
        vars: vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<BTreeMap<_, _>>(),
        auth_file: None,
        codex_auth_file: None,
    }
}

#[test]
fn resolve_credential_for_env_uses_explicit_snapshot() {
    let env = explicit_env(&[("OCEAN_DEEPSEEK_API_KEY", FAKE_KEY)]);
    let credential = resolve_credential_for_env(&env, &ProviderId::DeepSeek)
        .expect("deepseek resolves")
        .expect("credential from env");
    assert_eq!(credential.secret.expose(), FAKE_KEY);
    assert_eq!(
        credential.source,
        CredentialSource::Env {
            name: "OCEAN_DEEPSEEK_API_KEY".into()
        }
    );

    let empty = explicit_env(&[]);
    assert!(resolve_credential_for_env(&empty, &ProviderId::DeepSeek)
        .expect("empty env is not an error")
        .is_none());
}

#[test]
fn credential_resolvers_read_process_env() {
    let dir = tempfile::tempdir().unwrap();
    isolate(dir.path());

    // No key anywhere: from_env agrees with the explicit-snapshot resolver.
    assert!(resolve_credential_from_env(&ProviderId::DeepSeek)
        .unwrap()
        .is_none());
    assert_eq!(resolve_xai_api_key(), None);

    // Process env key: from_env matches for_env(from_process()).
    std::env::set_var("OCEAN_DEEPSEEK_API_KEY", FAKE_KEY);
    let from_env = resolve_credential_from_env(&ProviderId::DeepSeek)
        .unwrap()
        .expect("credential from process env");
    assert_eq!(from_env.secret.expose(), FAKE_KEY);
    assert_eq!(
        Some(from_env),
        resolve_credential_for_env(&ProviderEnv::from_process(), &ProviderId::DeepSeek).unwrap()
    );

    // The deepseek key must not leak into the xAI resolver.
    assert_eq!(resolve_xai_api_key(), None);
    std::env::set_var("XAI_API_KEY", FAKE_KEY);
    assert_eq!(resolve_xai_api_key().as_deref(), Some(FAKE_KEY));
}
