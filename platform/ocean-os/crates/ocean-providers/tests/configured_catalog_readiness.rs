use ocean_providers::{configured_models, configured_routes, ProviderEnv};

fn xai_env() -> ProviderEnv {
    let mut env = ProviderEnv::default();
    env.vars
        .insert("XAI_API_KEY".into(), "synthetic-xai-key".into());
    env
}

fn assert_readiness<'a>(ready: impl Iterator<Item = &'a bool>, expected: bool) {
    let ready: Vec<_> = ready.copied().collect();
    assert!(!ready.is_empty(), "expected at least one xai entry");
    assert!(ready.iter().all(|ready| *ready == expected));
}

#[test]
fn configured_models_project_xai_key_readiness() {
    let unconfigured = configured_models(&ProviderEnv::default());
    assert_readiness(
        unconfigured
            .iter()
            .filter(|row| row.model.id.starts_with("xai/"))
            .map(|row| &row.ready),
        false,
    );

    let configured = configured_models(&xai_env());
    assert_readiness(
        configured
            .iter()
            .filter(|row| row.model.id.starts_with("xai/"))
            .map(|row| &row.ready),
        true,
    );
}

#[test]
fn configured_routes_project_xai_key_readiness() {
    let unconfigured = configured_routes(&ProviderEnv::default());
    assert_readiness(
        unconfigured
            .iter()
            .filter(|route| route.provider == "xai")
            .map(|route| &route.ready),
        false,
    );

    let configured = configured_routes(&xai_env());
    assert_readiness(
        configured
            .iter()
            .filter(|route| route.provider == "xai")
            .map(|route| &route.ready),
        true,
    );
}
