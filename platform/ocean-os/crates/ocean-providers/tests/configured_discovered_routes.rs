use std::collections::BTreeMap;

use ocean_providers::{
    configured_discovered_routes, DiscoveredLocalModels, ModelRoute, ProviderEnv, MESH_PEERS_ENV,
};

const OLLAMA_URL: &str = "http://127.0.0.1:11434/v1";
const PEER_URL: &str = "http://100.64.0.7:11434/v1";

fn env(vars: &[(&str, &str)]) -> ProviderEnv {
    ProviderEnv {
        vars: vars
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect::<BTreeMap<_, _>>(),
        ..Default::default()
    }
}

fn ollama_env() -> ProviderEnv {
    env(&[
        ("OCEAN_PROVIDER", "ollama"),
        ("OCEAN_OLLAMA_BASE_URL", OLLAMA_URL),
    ])
}

fn source(
    provider: &str,
    base_url: &str,
    models: &[&str],
    reachable: bool,
) -> DiscoveredLocalModels {
    DiscoveredLocalModels {
        provider: provider.into(),
        base_url: base_url.into(),
        models: models.iter().map(|model| (*model).into()).collect(),
        reachable,
        ..Default::default()
    }
}

fn ids(rows: &[ModelRoute]) -> Vec<&str> {
    rows.iter().map(|row| row.id.as_str()).collect()
}

#[test]
fn empty_discovered_slice_gives_an_empty_vec() {
    assert!(configured_discovered_routes(&ollama_env(), &[]).is_empty());
    let empty = source("ollama", OLLAMA_URL, &[], true);
    assert!(configured_discovered_routes(&ollama_env(), &[empty]).is_empty());
}

#[test]
fn ids_are_qualified_with_the_discovering_provider() {
    let found = [source(
        "ollama",
        OLLAMA_URL,
        &["llama3.2", "qwen3:8b"],
        true,
    )];
    let rows = configured_discovered_routes(&ollama_env(), &found);
    assert_eq!(ids(&rows), ["ollama/llama3.2", "ollama/qwen3:8b"]);
    assert_eq!(rows[0].provider, "ollama");
    assert_eq!(rows[0].model_id, "llama3.2");
}

#[test]
fn a_model_listed_twice_yields_one_route() {
    let found = [
        source("ollama", OLLAMA_URL, &["llama3.2", "llama3.2"], true),
        source("ollama", OLLAMA_URL, &["llama3.2", "qwen3:8b"], true),
    ];
    let rows = configured_discovered_routes(&ollama_env(), &found);
    assert_eq!(ids(&rows), ["ollama/llama3.2", "ollama/qwen3:8b"]);
}

#[test]
fn an_unreachable_mesh_source_is_not_ready() {
    let env = env(&[
        (MESH_PEERS_ENV, "studio=http://100.64.0.7:11434/v1/"),
        ("OCEAN_PROVIDER", "ollama"),
    ]);
    let up = [source("mesh", PEER_URL, &["qwen3.8:27b-nvfp4"], true)];
    let rows = configured_discovered_routes(&env, &up);
    assert_eq!(ids(&rows), ["mesh/qwen3.8:27b-nvfp4@studio"]);
    assert!(rows[0].ready);

    let down = [source("mesh", PEER_URL, &["qwen3.8:27b-nvfp4"], false)];
    let rows = configured_discovered_routes(&env, &down);
    assert_eq!(ids(&rows), ["mesh/qwen3.8:27b-nvfp4@studio"]);
    assert!(!rows[0].ready);
}

#[test]
fn a_source_that_does_not_resolve_back_to_its_base_url_is_skipped() {
    let found = [source(
        "ollama",
        "http://10.9.9.9:11434/v1",
        &["llama3.2"],
        true,
    )];
    assert!(configured_discovered_routes(&ollama_env(), &found).is_empty());
}
