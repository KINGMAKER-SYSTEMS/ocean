use ocean_providers::{
    ModelSelection, ProviderConfig, ProviderEnv, ProviderId, ENV_PROVIDER_FALLBACK,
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

fn has_claude_fallback(
    env: &ProviderEnv,
    primary: &ModelSelection,
    permits: impl Fn(&ModelSelection) -> bool,
) -> bool {
    let primary = ProviderConfig {
        selection: primary.clone(),
        credential: None,
        hub: None,
        account_id: None,
    };
    ocean_providers::has_claude_fallback(env, &[primary], None, permits)
}

fn selection(provider: ProviderId, base_url: &str) -> ModelSelection {
    ModelSelection {
        provider,
        model: "m".into(),
        base_url: base_url.into(),
        context_window: 8192,
        max_output_tokens: 1024,
    }
}

fn hosted() -> ModelSelection {
    selection(ProviderId::OpenAi, "https://api.openai.com/v1")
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
        let primary = selection(primary, "https://example.com/v1");
        assert!(
            !has_claude_fallback(&env, &primary, |_| true),
            "{primary:?}"
        );
    }
}

#[test]
fn hosted_primary_can_use_a_claude_fallback_without_credentials() {
    let env = hosted_env("deepseek-flash, claude-sonnet-5-5");
    assert!(has_claude_fallback(&env, &hosted(), |_| true));
}

#[test]
fn permits_can_veto_a_claude_fallback() {
    let env = hosted_env("deepseek-flash, claude-sonnet-5-5");
    assert!(!has_claude_fallback(&env, &hosted(), |_| false));
}

#[test]
fn fallback_order_without_a_claude_code_alias_has_no_claude_fallback() {
    let env = hosted_env("deepseek-flash, gemini-4-hydrogen");
    assert!(!has_claude_fallback(&env, &hosted(), |_| true));
}

#[test]
fn loopback_openai_compatible_primary_has_no_claude_fallback() {
    let env = hosted_env("deepseek-flash, claude-sonnet-5-5");
    for url in [
        "http://127.0.0.1:8080/v1",
        "http://localhost:8000/v1",
        "http://[::1]:8080/v1",
    ] {
        let primary = selection(ProviderId::OpenAiCompatible, url);
        assert!(!has_claude_fallback(&env, &primary, |_| true), "{url}");
    }
}

#[test]
fn remote_openai_compatible_primary_keeps_its_claude_fallback() {
    let env = hosted_env("deepseek-flash, claude-sonnet-5-5");
    let primary = selection(ProviderId::OpenAiCompatible, "https://llm.example.com/v1");
    assert!(has_claude_fallback(&env, &primary, |_| true));
}
