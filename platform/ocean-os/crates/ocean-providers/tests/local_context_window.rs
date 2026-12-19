use ocean_providers::{configured_local_context_window, ProviderEnv};

const KEY: &str = "OCEAN_LOCAL_CONTEXT_WINDOWS";

fn env_with(json: Option<&str>) -> ProviderEnv {
    let mut env = ProviderEnv::default();
    if let Some(json) = json {
        env.vars.insert(KEY.into(), json.into());
    }
    env
}

fn window(json: Option<&str>, provider: &str, model: &str, max_output: u32) -> Option<u32> {
    configured_local_context_window(&env_with(json), provider, model, max_output)
}

#[test]
fn matching_local_entry_returns_window() {
    let json = r#"{"ollama/qwen3":32768}"#;
    assert_eq!(window(Some(json), "ollama", "qwen3", 2_048), Some(32_768));
}

#[test]
fn every_local_provider_is_accepted() {
    for provider in ["ollama", "llama-cpp", "openai-compatible", "mesh"] {
        let json = format!(r#"{{"{provider}/m":65536}}"#);
        assert_eq!(window(Some(&json), provider, "m", 2_048), Some(65_536));
    }
}

#[test]
fn hosted_provider_returns_none_even_with_entry() {
    let json = r#"{"anthropic/claude-x":500000}"#;
    assert_eq!(window(Some(json), "anthropic", "claude-x", 2_048), None);
}

#[test]
fn missing_env_var_returns_none() {
    assert_eq!(window(None, "ollama", "qwen3", 2_048), None);
}

#[test]
fn invalid_json_returns_none() {
    assert_eq!(window(Some("{not json"), "ollama", "qwen3", 2_048), None);
}

#[test]
fn missing_key_returns_none() {
    let json = r#"{"ollama/other":32768}"#;
    assert_eq!(window(Some(json), "ollama", "qwen3", 2_048), None);
    // Keys are provider-qualified; a bare model name does not match.
    assert_eq!(
        window(Some(r#"{"qwen3":32768}"#), "ollama", "qwen3", 2_048),
        None
    );
}

#[test]
fn non_integer_value_returns_none() {
    for json in [
        r#"{"ollama/qwen3":"32768"}"#,
        r#"{"ollama/qwen3":32768.5}"#,
        r#"{"ollama/qwen3":-1}"#,
        r#"{"ollama/qwen3":null}"#,
    ] {
        assert_eq!(window(Some(json), "ollama", "qwen3", 2_048), None, "{json}");
    }
}

#[test]
fn value_above_u32_max_returns_none() {
    let json = format!(r#"{{"ollama/qwen3":{}}}"#, u64::from(u32::MAX) + 1);
    assert_eq!(window(Some(&json), "ollama", "qwen3", 2_048), None);
    let json = format!(r#"{{"ollama/qwen3":{}}}"#, u32::MAX);
    assert_eq!(
        window(Some(&json), "ollama", "qwen3", 2_048),
        Some(u32::MAX)
    );
}

#[test]
fn window_not_above_max_output_returns_none() {
    let json = r#"{"ollama/qwen3":4096}"#;
    assert_eq!(window(Some(json), "ollama", "qwen3", 4_096), None);
    assert_eq!(window(Some(json), "ollama", "qwen3", 8_192), None);
    assert_eq!(window(Some(json), "ollama", "qwen3", 4_095), Some(4_096));
}
