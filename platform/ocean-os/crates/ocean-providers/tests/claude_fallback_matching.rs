use ocean_providers::{
    has_claude_fallback, has_claude_fallback_matching, ProviderEnv, ProviderId,
    ENV_PROVIDER_FALLBACK,
};

fn hosted_env(fallback_order: &str) -> ProviderEnv {
    ProviderEnv {
        vars: [
            ("OCEAN_PROVIDER", "openai"),
            ("OCEAN_MODEL", "gpt-6-astra"),
            (ENV_PROVIDER_FALLBACK, fallback_order),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect(),
        auth_file: None,
        codex_auth_file: None,
    }
}

#[test]
fn claude_code_local_and_mesh_primaries_cannot_use_claude_fallback() {
    let env = hosted_env("claude-sonnet-5-5");
    for primary in [
        ProviderId::ClaudeCode,
        ProviderId::Ollama,
        ProviderId::LlamaCpp,
        ProviderId::Mesh,
    ] {
        assert!(!has_claude_fallback(&env, &primary), "{primary:?}");
        assert!(
            !has_claude_fallback_matching(&env, &primary, |_| true),
            "{primary:?}"
        );
    }
}

#[test]
fn hosted_primary_can_use_a_claude_fallback_without_credentials() {
    let env = hosted_env("deepseek-flash, claude-sonnet-5-5");
    assert!(has_claude_fallback(&env, &ProviderId::OpenAi));
}

#[test]
fn permits_can_veto_a_claude_fallback() {
    let env = hosted_env("deepseek-flash, claude-sonnet-5-5");
    assert!(!has_claude_fallback_matching(
        &env,
        &ProviderId::OpenAi,
        |_| false
    ));
}

#[test]
fn fallback_order_without_a_claude_code_alias_has_no_claude_fallback() {
    let env = hosted_env("deepseek-flash, gemini-4-hydrogen");
    assert!(!has_claude_fallback(&env, &ProviderId::OpenAi));
    assert!(!has_claude_fallback_matching(
        &env,
        &ProviderId::OpenAi,
        |_| true
    ));
}
