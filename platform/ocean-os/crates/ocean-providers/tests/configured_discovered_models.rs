use std::collections::BTreeMap;

use ocean_providers::{
    configured_discovered_models, DiscoveredLocalModels, ProviderEnv, MESH_PEERS_ENV,
};

const LOCAL_URL: &str = "http://127.0.0.1:11434/v1";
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

fn seat_env() -> ProviderEnv {
    env(&[
        ("OCEAN_PROVIDER", "openai-compatible"),
        ("OCEAN_OPENAI_BASE_URL", LOCAL_URL),
        ("OCEAN_OPENAI_API_KEY", "ollama"),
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

fn ids(rows: &[ocean_providers::ReadyModel]) -> Vec<&str> {
    rows.iter().map(|row| row.model.id.as_str()).collect()
}

#[test]
fn empty_input_gives_an_empty_list() {
    assert!(configured_discovered_models(&seat_env(), &[]).is_empty());
    let empty = source("openai-compatible", LOCAL_URL, &[], true);
    assert!(configured_discovered_models(&seat_env(), &[empty]).is_empty());
}

#[test]
fn a_bare_id_resolving_to_the_discovering_provider_is_listed_once() {
    let found = [source("openai-compatible", LOCAL_URL, &["seatC"], true)];
    let rows = configured_discovered_models(&seat_env(), &found);
    assert_eq!(ids(&rows), ["seatC"]);
    assert_eq!(rows[0].model.provider, "openai-compatible");
    assert!(rows[0].ready);
}

#[test]
fn a_known_catalog_id_is_not_relisted() {
    let found = [source(
        "openai-compatible",
        LOCAL_URL,
        &["gpt-4o", "seatC"],
        true,
    )];
    let rows = configured_discovered_models(&seat_env(), &found);
    assert_eq!(ids(&rows), ["seatC"]);
}

#[test]
fn a_duplicate_name_across_sources_appears_once() {
    let found = [
        source("openai-compatible", LOCAL_URL, &["seatC", "seatC"], true),
        source("openai-compatible", LOCAL_URL, &["seatC", "seatD"], true),
    ];
    let rows = configured_discovered_models(&seat_env(), &found);
    assert_eq!(ids(&rows), ["seatC", "seatD"]);
}

#[test]
fn an_unreachable_mesh_source_is_not_ready() {
    let env = env(&[
        (MESH_PEERS_ENV, "studio=http://100.64.0.7:11434/v1/"),
        ("OCEAN_PROVIDER", "ollama"),
    ]);
    let up = [source("mesh", PEER_URL, &["qwen3.8:27b-nvfp4"], true)];
    let rows = configured_discovered_models(&env, &up);
    assert_eq!(ids(&rows), ["qwen3.8:27b-nvfp4@studio"]);
    assert!(rows[0].ready);

    let down = [source("mesh", PEER_URL, &["qwen3.8:27b-nvfp4"], false)];
    let rows = configured_discovered_models(&env, &down);
    assert_eq!(ids(&rows), ["qwen3.8:27b-nvfp4@studio"]);
    assert!(!rows[0].ready);
}
