//! Direct tests for [`turn_fallback_candidates`]: the per-model
//! permit filter runs before provider dedupe on the hosted path, and a
//! failed local route only ever falls back to the aliases named in
//! [`ENV_LOCAL_FALLBACK`]. All values are injected through `ProviderEnv` —
//! no process env is mutated — and local providers need no credential to be
//! ready, so nothing here touches the network or this machine's config.

use ocean_providers::{
    resolve_provider_config, turn_fallback_candidates, ModelSelection, ProviderConfig, ProviderEnv,
    ProviderId, ENV_LOCAL_FALLBACK, ENV_PROVIDER_FALLBACK,
};

fn env(vars: &[(&str, &str)]) -> ProviderEnv {
    ProviderEnv {
        vars: vars
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect(),
        ..Default::default()
    }
}

/// A failed route, built directly: the hosted path reads only its provider
/// and the local path compares provider and model.
fn failed(provider: ProviderId, model: &str) -> ModelSelection {
    ModelSelection {
        provider,
        model: model.into(),
        base_url: "http://127.0.0.1:1/v1".into(),
        context_window: 16_384,
        max_output_tokens: 2_048,
    }
}

fn candidates(
    env: &ProviderEnv,
    failed: &ModelSelection,
    permits: impl Fn(&ModelSelection) -> bool,
) -> Vec<ProviderConfig> {
    let failed = ProviderConfig {
        selection: failed.clone(),
        credential: None,
        hub: None,
        account_id: None,
    };
    turn_fallback_candidates(env, &[failed], None, false, permits)
}

/// The selection a fallback alias resolves to, through the public resolver.
fn resolved(env: &ProviderEnv, model: &str) -> ModelSelection {
    let mut env = env.clone();
    env.vars.insert("OCEAN_MODEL".into(), model.into());
    resolve_provider_config(&env).unwrap().selection
}

#[test]
fn an_all_rejecting_permit_returns_no_candidates() {
    // Hosted path: a ready alternate exists, so only the permit can empty it.
    let hosted = env(&[
        ("DEEPSEEK_API_KEY", "sk-test"),
        (ENV_PROVIDER_FALLBACK, "deepseek-flash"),
    ]);
    assert!(candidates(&hosted, &failed(ProviderId::Xai, "grok-4"), |_| false).is_empty());

    // Local path: same, with a ready local alias named in the env var.
    let local = env(&[(ENV_LOCAL_FALLBACK, "ollama/a")]);
    assert!(candidates(&local, &failed(ProviderId::Ollama, "z"), |_| false).is_empty());
}

#[test]
fn a_disallowed_model_cannot_hide_an_allowed_one_on_the_same_provider() {
    // Two aliases for one alternate provider (DeepSeek), in priority order.
    let env = env(&[
        ("DEEPSEEK_API_KEY", "sk-test"),
        (ENV_PROVIDER_FALLBACK, "deepseek-v4-pro,deepseek-flash"),
    ]);
    let pro = resolved(&env, "deepseek-v4-pro");
    let flash = resolved(&env, "deepseek-flash");
    assert_eq!(pro.provider, ProviderId::DeepSeek);
    assert_eq!(flash.provider, ProviderId::DeepSeek);
    assert_ne!(pro.model, flash.model);
    let failed = failed(ProviderId::Xai, "grok-4");

    // With everything allowed, the per-provider dedupe keeps the first alias.
    let both = candidates(&env, &failed, |_| true);
    assert_eq!(both.len(), 1);
    assert_eq!(both[0].selection, pro);

    // Rejecting the first model must not consume the provider slot for the
    // second: permits filter before dedupe, so the allowed model on the same
    // alternate provider is still returned.
    let only_flash = candidates(&env, &failed, |s| s.model != pro.model);
    assert_eq!(only_flash.len(), 1);
    assert_eq!(only_flash[0].selection, flash);
}

#[test]
fn a_local_failure_without_local_fallback_env_has_no_candidates() {
    // A ready hosted fallback is never used for a failed local route.
    let env = env(&[
        ("DEEPSEEK_API_KEY", "sk-test"),
        (ENV_PROVIDER_FALLBACK, "deepseek-flash"),
    ]);
    assert!(candidates(&env, &failed(ProviderId::Ollama, "z"), |_| true).is_empty());
}

#[test]
fn local_fallback_resolves_only_the_non_empty_aliases() {
    // The blank middle entry is dropped, not resolved; the two real aliases
    // resolve to their local routes, and a same-provider route with a
    // different model stays eligible (only the exact failed route is
    // excluded).
    let env = env(&[(ENV_LOCAL_FALLBACK, "ollama/a, ,llama-cpp/b")]);
    let found = candidates(&env, &failed(ProviderId::Ollama, "z"), |_| true);
    let routes: Vec<_> = found
        .iter()
        .map(|c| (c.selection.provider.as_str(), c.selection.model.as_str()))
        .collect();
    assert_eq!(
        routes,
        vec![("ollama", "a"), ("llama-cpp", "b")],
        "only the non-empty aliases resolve"
    );
}
