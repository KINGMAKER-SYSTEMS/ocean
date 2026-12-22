use ocean_providers::{configured_local_vision, ProviderEnv};

fn vision(json: Option<&str>, provider: &str, model: &str) -> Option<bool> {
    let mut env = ProviderEnv::default();
    if let Some(json) = json {
        env.vars.insert("OCEAN_LOCAL_VISION".into(), json.into());
    }
    configured_local_vision(&env, provider, model)
}

#[test]
fn only_a_true_or_false_for_the_exact_local_route_counts() {
    let json = r#"{"ollama/Qwen:tag":true,"mesh/qwen@peer":false,"openai-compatible/m":true,
        "llama-cpp/m":"true","ollama/one":1,"deepseek/x":true}"#;
    for (provider, model, expected) in [
        ("ollama", "Qwen:tag", Some(true)),
        ("mesh", "qwen@peer", Some(false)),
        ("openai-compatible", "m", Some(true)),
        // Another route, tag or letter case is another model.
        ("ollama", "qwen:tag", None),
        ("mesh", "qwen", None),
        ("ollama", "m", None),
        // Not a JSON boolean, and not a local route.
        ("llama-cpp", "m", None),
        ("ollama", "one", None),
        ("deepseek", "x", None),
    ] {
        assert_eq!(
            vision(Some(json), provider, model),
            expected,
            "{provider}/{model}"
        );
    }
    for json in [None, Some("{"), Some("[]"), Some("true")] {
        assert_eq!(vision(json, "ollama", "Qwen:tag"), None, "{json:?}");
    }
}
