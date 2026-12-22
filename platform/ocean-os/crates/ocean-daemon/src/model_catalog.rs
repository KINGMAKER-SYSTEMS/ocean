use super::AppState;
use axum::{
    extract::{Query, State},
    Json,
};
use serde_json::json;
use std::collections::{HashMap, HashSet};

#[derive(Debug, serde::Deserialize)]
pub(super) struct ModelSetRequest {
    pub(super) model: String,
}

pub(super) async fn model_get(State(state): State<AppState>) -> Json<serde_json::Value> {
    let (provider, model) = state.runtime.current_model();
    Json(json!({"ok": true, "provider": provider, "model": model}))
}

#[derive(Default, serde::Deserialize)]
pub(super) struct ModelsQuery {
    #[serde(default)]
    pub(super) pull_peers: bool,
}

/// List the models the daemon can route to, the currently selected one, and
/// each credentialed provider's non-secret login readiness in `provider_accounts`.
pub(super) async fn models_list(
    State(state): State<AppState>,
    Query(query): Query<ModelsQuery>,
) -> Json<serde_json::Value> {
    let (provider, model) = state.runtime.current_model();
    let env = state.provider_logins.models_provider_env();
    // A client may require readiness before sending the turn that would renew
    // an expired borrowed login. Refresh before resolving the catalog rows.
    ocean_agent::ensure_native_claude_fresh(env.clone()).await;
    // Per-model readiness (credential visible to THIS daemon process) so a
    // picker can tell the menu apart from what's actually selectable. Additive:
    // entries keep id/provider/label top-level and gain ready/credential_source.
    // Auth-file reads are blocking I/O, so they ride spawn_blocking.
    let (mut models, mut routes, auth_file, native_status, provider_accounts) =
        tokio::task::spawn_blocking(move || {
            let native_status = [
                ocean_providers::ProviderId::Grok,
                ocean_providers::ProviderId::Cursor,
                ocean_providers::ProviderId::Antigravity,
            ]
            .into_iter()
            .map(|provider| {
                let status = ocean_providers::native_cli_status(&provider);
                (
                    provider.as_str().to_owned(),
                    match status {
                        ocean_providers::NativeCliStatus::Ready => "signed in",
                        ocean_providers::NativeCliStatus::Unauthenticated => "not signed in",
                        ocean_providers::NativeCliStatus::OutOfCredit => "out of credit",
                        ocean_providers::NativeCliStatus::Unavailable => "CLI unavailable",
                    }
                    .to_owned(),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
            let mut models = ocean_providers::configured_models(&env);
            let mut routes = ocean_providers::configured_routes(&env);
            let antigravity = antigravity_routes(&env.vars);
            models.extend(antigravity.iter().map(|route| ocean_providers::ReadyModel {
                model: ocean_providers::KnownModel {
                    id: route.id.clone(),
                    provider: route.provider.clone(),
                    label: route.label.clone(),
                },
                ready: route.ready,
                unready: route.unready,
                effort_levels: Vec::new(),
                credential_source: None,
            }));
            routes.extend(antigravity);
            let provider_accounts = super::provider_auth::provider_account_statuses(
                &env,
                &ocean_agent::cooling_accounts(),
            );
            (
                models,
                routes,
                env.auth_file,
                native_status,
                provider_accounts,
            )
        })
        .await
        .unwrap_or_default();
    // Models the configured local / OpenAI-compatible endpoints actually
    // serve. Additive and best-effort: an endpoint that is down or slow adds
    // nothing, and the static catalog above is returned as it always was.
    let (env, discovered) = discovered_local_models().await;
    // A configured Ollama tag covered by discovery uses that digest's picker
    // entry. Configured routes outside the native listing remain available.
    routes.retain(|route| {
        !discovered.iter().any(|source| {
            route.provider == "ollama"
                && source.provider == route.provider
                && source.ollama_tags.contains_key(&route.model_id)
        })
    });
    let pull_peers = if query.pull_peers {
        Some(super::model_pull::pull_peers(&env).await)
    } else {
        None
    };
    let picker_env = env.clone();
    let picker_discovered = discovered.clone();
    let (local_models, local_routes) = discovered_local_entries(env, discovered).await;
    models.extend(local_models);
    for route in local_routes {
        if let Some(listed) = routes.iter_mut().find(|listed| listed.id == route.id) {
            listed.label = route.label;
        } else {
            routes.push(route);
        }
    }
    if let Some(auth_file) = auth_file {
        // The normal turn path refreshes OAuth before resolving a credential.
        // Model discovery has its own request path, so refresh this block first
        // or an expired token would hide the model choices that could renew it.
        ocean_agent::ensure_oauth_provider_fresh(&auth_file, "openai-chatgpt").await;
    }
    // ChatGPT-plan availability is account-specific. A configured OAuth
    // credential alone must not make every bundled GPT route appear usable.
    // Refresh this list whenever the picker is opened, including after account
    // switches, and only mark routes present in that account's public catalog.
    let listed = chatgpt_plan_models().await;
    if let Some(account_models) = listed.as_ref() {
        // The supported catalog is account-scoped and can change without an
        // Ocean release. Replace the bundled ChatGPT entries with exactly the
        // slugs and display names returned for this signed-in account.
        routes.retain(|route| route.provider != "openai-chatgpt");
        routes.extend(account_model_routes(account_models));
    }
    let listed_ids = listed
        .as_ref()
        .map(|models| listed_model_ids(models))
        .unwrap_or_default();
    for model in models
        .iter_mut()
        .filter(|model| model.model.provider == "openai-chatgpt")
    {
        model.ready = listed_ids.contains(&model.model.id);
        if model.ready {
            model.unready = Default::default();
        } else {
            model.credential_source = None;
        }
    }
    for route in routes
        .iter_mut()
        .filter(|route| route.provider == "openai-chatgpt")
    {
        route.ready = listed_ids.contains(&route.model_id);
    }
    let current_route = format!("{provider}/{model}");
    let config_dir = state.runtime.config_dir().to_owned();
    let (models, routes, picker, local, env) = tokio::task::spawn_blocking(move || {
        let mut local = catalog_local(&picker_env, &picker_discovered);
        // Apply observations after discovery and OAuth refresh have finalized the rows.
        let picker = catalog_picker(
            &config_dir,
            &picker_env,
            &picker_discovered,
            &current_route,
            &mut models,
            &mut routes,
            &mut local,
        );
        (models, routes, picker, local, picker_env)
    })
    .await
    .unwrap_or_else(|_| {
        let env = ocean_providers::ProviderEnv::default();
        (Vec::new(), Vec::new(), json!([]), HashMap::new(), env)
    });
    // Sandbox profile per native CLI route; a provider absent here runs
    // unrestricted. AgentsWorld routes grok work through Ocean only when this
    // says grok is sandboxed.
    let native_sandbox: std::collections::BTreeMap<_, _> = ["grok", "cursor", "antigravity"]
        .into_iter()
        .filter_map(|p| {
            ocean_protocol::providers::native_cli::native_cli_sandbox(p).map(|s| (p, s))
        })
        .collect();
    let models: Vec<_> = models
        .iter()
        .map(|model| {
            with_local(
                &env,
                &model.model.provider,
                &model.model.id,
                json!(model),
                &local,
            )
        })
        .collect();
    let routes: Vec<_> = routes
        .iter()
        .map(|route| {
            with_local(
                &env,
                &route.provider,
                &route.model_id,
                super::model_picker::route_entry(route),
                &local,
            )
        })
        .collect();
    Json(json!({
        "ok": true,
        "current": { "provider": provider, "model": model, "route": format!("{provider}/{model}") },
        "models": models,
        "routes": routes,
        "picker": picker,
        "pull_peers": pull_peers,
        "provider_accounts": provider_accounts,
        "native_cli_status": native_status,
        "native_cli_sandbox": native_sandbox,
        // This daemon enforces an agent package's `fallback` allowlist (#952).
        // AgentsWorld refuses to run Foreman through a daemon that does not say so,
        // because an older build silently ignores the key.
        "agent_fallback": true,
        // This daemon honors a turn's `exact_model`; an older build ignores it.
        "exact_model": true,
    }))
}

type CatalogLocal = HashMap<String, ocean_providers::LocalModelState>;

fn catalog_local(
    env: &ocean_providers::ProviderEnv,
    discovered: &[ocean_providers::DiscoveredLocalModels],
) -> CatalogLocal {
    let peers = ocean_providers::mesh_peers(env);
    discovered
        .iter()
        .flat_map(|source| {
            let peer = peers.iter().find(|peer| {
                peer.base_url.trim_end_matches('/') == source.base_url.trim_end_matches('/')
            });
            source.local.iter().map(move |(model, state)| {
                let id = if source.provider == "mesh" {
                    format!(
                        "{}/{}@{}",
                        source.provider,
                        model,
                        peer.map_or("", |peer| peer.name.as_str())
                    )
                } else {
                    format!("{}/{}", source.provider, model)
                };
                (id, state.clone())
            })
        })
        .collect()
}

fn merge_local(
    direct: &mut ocean_providers::LocalModelState,
    mesh: &ocean_providers::LocalModelState,
) {
    if mesh.loaded == Some(true) && direct.loaded != Some(true) {
        direct.context_window = mesh.context_window.or(direct.context_window);
        direct.expires_at = mesh.expires_at.clone().or(direct.expires_at.take());
    }
    direct.loaded = direct.loaded.max(mesh.loaded);
    direct.context_window = direct.context_window.or(mesh.context_window);
    direct.size_bytes = direct.size_bytes.or(mesh.size_bytes);
    direct.expires_at = direct.expires_at.take().or_else(|| mesh.expires_at.clone());
    direct.endpoint = direct.endpoint.take().or_else(|| mesh.endpoint.clone());
    direct.vision = direct.vision.or(mesh.vision);
}

/// All catalog projections use the same provider/model key and endpoint identity.
fn with_local(
    env: &ocean_providers::ProviderEnv,
    provider: &str,
    id: &str,
    mut entry: serde_json::Value,
    local: &CatalogLocal,
) -> serde_json::Value {
    if matches!(
        provider,
        "ollama" | "llama-cpp" | "mesh" | "openai-compatible"
    ) {
        let key = format!("{provider}/{id}");
        let mut state = local.get(&key).cloned().unwrap_or_default();
        state.endpoint = if provider == "mesh" {
            id.rsplit_once('@').map(|(_, peer)| peer.to_owned())
        } else {
            state.endpoint.or_else(|| Some("local".to_owned()))
        };
        state.vision = ocean_providers::configured_local_vision(env, provider, id).or(state.vision);
        entry["local"] = json!(state);
    }
    entry
}

fn catalog_picker(
    config_dir: &std::path::Path,
    env: &ocean_providers::ProviderEnv,
    discovered: &[ocean_providers::DiscoveredLocalModels],
    current_route: &str,
    models: &mut Vec<ocean_providers::ReadyModel>,
    routes: &mut Vec<ocean_providers::ModelRoute>,
    local: &mut CatalogLocal,
) -> serde_json::Value {
    ocean_providers::RefusalStore::in_config_dir(config_dir)
        .projection()
        .apply_catalog(env, models, routes);
    let twins = super::local_model_discovery::catalog_twins(
        &ocean_providers::mesh_peers(env),
        discovered,
        routes,
    );
    if !twins.is_empty() {
        // Legacy rows must still round-trip as bare IDs. If only the mesh ID
        // resolves bare, keep that row and give it the same serving metadata.
        let bare_direct: HashSet<_> = models
            .iter()
            .filter(|m| m.model.provider == "ollama")
            .map(|m| format!("ollama/{}", m.model.id))
            .collect();
        models.retain(|m| {
            m.model.provider != "mesh"
                || !twins
                    .get(&format!("mesh/{}", m.model.id))
                    .is_some_and(|id| bare_direct.contains(id))
        });
        routes.retain(|route| !twins.contains_key(&route.id));
        for (mesh, direct) in &twins {
            if let Some(route) = routes.iter_mut().find(|r| r.id == *direct) {
                route.aliases.push(mesh.clone());
            }
            let mesh_state = local.remove(mesh).unwrap_or_default();
            let state = local.entry(direct.clone()).or_default();
            merge_local(state, &mesh_state);
            let merged = state.clone();
            local.insert(mesh.clone(), merged);
        }
    }
    let current_route = twins
        .get(current_route)
        .map_or(current_route, String::as_str);
    // Hide local routes missing from a fresh endpoint listing. Direct
    // selection by id remains available.
    let offered: Vec<_> = routes
        .iter()
        .filter(|route| {
            ocean_providers::local_route_listed(env, &route.id, discovered) != Some(false)
        })
        .cloned()
        .collect();
    let show = super::model_picker::id_list(env.get(super::model_picker::SHOW_ENV));
    let hide = super::model_picker::id_list(env.get(super::model_picker::HIDE_ENV));
    let mut picker = super::model_picker::build(&offered, current_route, &show, &hide);
    for group in picker.as_array_mut().into_iter().flatten() {
        for entry in group["models"].as_array_mut().into_iter().flatten() {
            let provider = entry["provider"].as_str().unwrap_or_default().to_owned();
            let id = entry["model_id"].as_str().unwrap_or_default().to_owned();
            *entry = with_local(env, &provider, &id, entry.take(), local);
        }
    }
    picker
}

/// The process environment and the tool-capable models its configured local
/// endpoints currently serve. Blocking reads ride `spawn_blocking`.
async fn discovered_local_models() -> (
    ocean_providers::ProviderEnv,
    Vec<ocean_providers::DiscoveredLocalModels>,
) {
    let (env, sources) = tokio::task::spawn_blocking(|| {
        let env = ocean_providers::ProviderEnv::from_process();
        let sources = ocean_providers::local_model_sources(&env);
        (env, sources)
    })
    .await
    .unwrap_or_default();
    if sources.is_empty() {
        return (env, Vec::new());
    }
    let discovered = super::local_model_discovery::shared()
        .discovered(&sources)
        .await;
    (env, discovered)
}

/// Picker entries (legacy bare ids, qualified routes) for discovered models.
async fn discovered_local_entries(
    env: ocean_providers::ProviderEnv,
    discovered: Vec<ocean_providers::DiscoveredLocalModels>,
) -> (
    Vec<ocean_providers::ReadyModel>,
    Vec<ocean_providers::ModelRoute>,
) {
    if discovered.is_empty() {
        return Default::default();
    }
    tokio::task::spawn_blocking(move || {
        (
            ocean_providers::configured_discovered_models(&env, &discovered),
            ocean_providers::configured_discovered_routes(&env, &discovered),
        )
    })
    .await
    .unwrap_or_default()
}

fn antigravity_routes(
    vars: &std::collections::BTreeMap<String, String>,
) -> Vec<ocean_providers::ModelRoute> {
    collapse_antigravity_efforts(ocean_providers::antigravity_models(vars))
}

/// Effort suffixes `agy models` lists one id per (`gemini-4-neon-high`), in
/// the order they are offered.
const ANTIGRAVITY_EFFORTS: [&str; 4] = ["low", "medium", "high", "xhigh"];

/// One route per Antigravity model instead of one per effort. `agy` lists
/// `gemini-4-neon-low`, `-medium`, `-high`, `-xhigh` as separate models; they
/// become `antigravity/gemini-4-neon-high` (the default, else the highest
/// listed below it) with `effort_levels` naming the listed efforts. The
/// native CLI encoder swaps the suffix for the effort picked on a turn.
/// Ids without an effort suffix stay as listed.
fn collapse_antigravity_efforts(models: Vec<(String, String)>) -> Vec<ocean_providers::ModelRoute> {
    let split = |id: &str| {
        ANTIGRAVITY_EFFORTS.iter().find_map(|effort| {
            id.strip_suffix(effort)
                .and_then(|base| base.strip_suffix('-'))
                .map(|base| (base.to_owned(), *effort))
        })
    };
    // base -> (label without the effort, listed efforts), in first-seen order.
    let mut order: Vec<String> = Vec::new();
    let mut found: std::collections::HashMap<String, (String, Vec<&str>)> =
        std::collections::HashMap::new();
    for (model_id, label) in models {
        let label = ocean_providers::model_display_label(&label);
        let (base, effort, label) = match split(&model_id) {
            Some((base, effort)) => {
                let trimmed = label
                    .rsplit_once(" (")
                    .filter(|(_, tail)| tail.trim_end_matches(')').eq_ignore_ascii_case(effort))
                    .map_or(label, |(head, _)| head);
                (base, Some(effort), trimmed)
            }
            None => (model_id.clone(), None, label),
        };
        let entry = found.entry(base.clone()).or_insert_with(|| {
            order.push(base.clone());
            (
                ocean_providers::model_display_label(label).to_owned(),
                Vec::new(),
            )
        });
        if let Some(effort) = effort {
            entry.1.push(effort);
        }
    }
    order
        .into_iter()
        .filter_map(|base| {
            let (label, efforts) = found.remove(&base)?;
            let efforts: Vec<&str> = ANTIGRAVITY_EFFORTS
                .into_iter()
                .filter(|effort| efforts.contains(effort))
                .collect();
            let default = if efforts.contains(&"high") {
                Some("high")
            } else {
                efforts
                    .iter()
                    .rev()
                    .find(|e| **e != "xhigh")
                    .or(efforts.last())
                    .copied()
            };
            let model_id = default.map_or(base.clone(), |effort| format!("{base}-{effort}"));
            Some(ocean_providers::ModelRoute {
                id: format!("antigravity/{model_id}"),
                model_id,
                provider: "antigravity".into(),
                label,
                ready: true,
                unready: Default::default(),
                effort_levels: efforts.into_iter().map(str::to_owned).collect(),
                aliases: Vec::new(),
            })
        })
        .collect()
}

/// Qualified ids of the discovered models, for "valid ids" error listings.
pub(super) async fn discovered_route_ids() -> Vec<String> {
    let (env, discovered) = discovered_local_models().await;
    let antigravity = tokio::task::spawn_blocking({
        let vars = env.vars.clone();
        move || antigravity_routes(&vars)
    });
    let (_, local_routes) = discovered_local_entries(env, discovered).await;
    local_routes
        .into_iter()
        .chain(antigravity.await.unwrap_or_default())
        .map(|route| route.id)
        .collect()
}

/// How a bare wire id the static catalog does not know maps onto the models
/// this daemon's configured local, OpenAI-compatible and mesh endpoints serve.
/// `GET /v1/models` lists a discovered model's bare `id`, so a session pin
/// must accept that id back and store it with its provider.
pub(super) async fn discovered_bare_model(name: &str) -> ocean_providers::BareLocalModel {
    let (env, discovered) = discovered_local_models().await;
    if discovered.is_empty() {
        return ocean_providers::BareLocalModel::NotServed;
    }
    let name = name.to_owned();
    tokio::task::spawn_blocking(move || {
        ocean_providers::discovered_bare_model(&env, &name, &discovered)
    })
    .await
    .unwrap_or(ocean_providers::BareLocalModel::NotServed)
}

/// Why `spec` cannot be selected, when it routes to a configured local or
/// OpenAI-compatible endpoint that answered and does not serve it as a
/// tool-capable model. `None` for every other selection, including one whose
/// endpoint has no usable listing: discovery can veto, never invent, a route.
pub(super) async fn unserved_local_selection(spec: &str) -> Option<String> {
    let (env, discovered) = discovered_local_models().await;
    match ocean_providers::check_local_selection(&env, spec, &discovered) {
        ocean_providers::LocalSelectionCheck::NotServed {
            provider,
            base_url,
            model,
        } => Some(format!(
            "model `{model}` is not a tool-capable model served by the {provider} endpoint at \
             {base_url}; GET /v1/models lists the models it serves"
        )),
        _ => None,
    }
}

/// Why a session pin cannot be selected, when the pair this handler persists
/// (`known.id` on `known.provider`, from [`ocean_providers::catalog_model`])
/// routes to a configured local or OpenAI-compatible endpoint that answered and
/// does not serve it as a tool-capable model. `None` for every other selection,
/// including one whose endpoint has no usable listing: discovery can veto,
/// never invent, a route.
///
/// The pair is checked, not the request string. A bare legacy id such as
/// `gpt-4o` resolves to the local endpoint under an ambient
/// `OCEAN_PROVIDER=openai-compatible` pin, yet is pinned on its catalog route
/// (`openai`); re-resolving the bare id would let an unrelated local endpoint
/// veto a valid hosted selection that worked before discovery existed.
pub(super) async fn unserved_local_pin(provider: &str, model: &str) -> Option<String> {
    unserved_local_selection(&format!("{provider}/{model}")).await
}

#[derive(serde::Deserialize)]
struct OpenAiModelsResponse {
    models: Vec<OpenAiListedModel>,
}

#[derive(serde::Deserialize)]
struct OpenAiListedModel {
    slug: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    visibility: Option<String>,
}

async fn chatgpt_plan_models() -> Option<Vec<OpenAiListedModel>> {
    let credential = tokio::task::spawn_blocking(|| {
        ocean_providers::resolve_credential_from_env(&ocean_providers::ProviderId::OpenAiChatGpt)
    })
    .await
    .ok()?
    .ok()??;
    let response = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .ok()?
        .get("https://api.openai.com/v1/models")
        .bearer_auth(credential.secret.expose())
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json::<OpenAiModelsResponse>()
        .await
        .ok()?;
    Some(
        response
            .models
            .into_iter()
            .filter(|model| model.visibility.as_deref() == Some("list"))
            .filter(|model| valid_chatgpt_slug(&model.slug))
            .collect(),
    )
}

fn valid_chatgpt_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn listed_model_ids(models: &[OpenAiListedModel]) -> HashSet<String> {
    models.iter().map(|model| model.slug.clone()).collect()
}

fn account_model_routes(models: &[OpenAiListedModel]) -> Vec<ocean_providers::ModelRoute> {
    models
        .iter()
        .map(|model| ocean_providers::ModelRoute {
            id: format!("openai-chatgpt/{}", model.slug),
            model_id: model.slug.clone(),
            provider: "openai-chatgpt".into(),
            label: model
                .display_name
                .as_deref()
                .map(ocean_providers::model_display_label)
                .filter(|name| !name.is_empty())
                .unwrap_or(&model.slug)
                .to_string(),
            ready: true,
            unready: Default::default(),
            effort_levels: ocean_providers::model_effort_levels(&model.slug)
                .iter()
                .map(|level| (*level).into())
                .collect(),
            aliases: Vec::new(),
        })
        .collect()
}

pub(super) async fn model_set(
    State(state): State<AppState>,
    Json(req): Json<ModelSetRequest>,
) -> Json<serde_json::Value> {
    // Without this an OpenAI-compatible daemon accepts any string at all,
    // because the endpoint is the resolver's catch-all for unknown ids.
    if let Some(error) = unserved_local_selection(&req.model).await {
        return Json(json!({"ok": false, "error": error}));
    }
    let selection = tokio::task::spawn_blocking(move || state.runtime.set_model(&req.model))
        .await
        .map_err(anyhow::Error::from)
        .and_then(|result| result);
    match selection {
        Ok((provider, model)) => {
            tracing::info!(provider, model, "model swapped");
            Json(json!({"ok": true, "provider": provider, "model": model}))
        }
        Err(e) => Json(json!({"ok": false, "error": e.to_string()})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_lists_each_model_once_with_its_efforts() {
        let listed = [
            ("gemini-4-neon-high", "Gemini 4 Neon (High)"),
            ("gemini-4-neon-xhigh", "Gemini 4 Neon (XHigh)"),
            ("gemini-4-neon-medium", "Gemini 4 Neon (Medium)"),
            ("gemini-4-neon-low", "Gemini 4 Neon (Low)"),
            ("gemini-4-carbon-medium", "Gemini 4 Carbon (Medium)"),
            ("gemini-4-carbon-low", "Gemini 4 Carbon (Low)"),
            ("claude-opus-5-5", "Claude Opus 5.5"),
            (
                "gemini-pro-orchestrator-neon",
                "Orchestrator (Neon) (Antigravity)",
            ),
        ]
        .map(|(id, label)| (id.to_owned(), label.to_owned()))
        .to_vec();
        let routes = collapse_antigravity_efforts(listed);
        let got: Vec<_> = routes
            .iter()
            .map(|r| (r.id.as_str(), r.label.as_str(), r.effort_levels.join(",")))
            .collect();
        assert_eq!(
            got,
            [
                (
                    "antigravity/gemini-4-neon-high",
                    "Gemini 4 Neon",
                    "low,medium,high,xhigh".into()
                ),
                (
                    "antigravity/gemini-4-carbon-medium",
                    "Gemini 4 Carbon",
                    "low,medium".into()
                ),
                (
                    "antigravity/claude-opus-5-5",
                    "Claude Opus 5.5",
                    String::new()
                ),
                (
                    "antigravity/gemini-pro-orchestrator-neon",
                    "Orchestrator Neon",
                    String::new()
                ),
            ]
        );
    }

    #[test]
    fn antigravity_collapses_gemini_helium_efforts_without_the_4() {
        // The helium ids carry no `-4-`; they still collapse to one route
        // whose default is the highest standard effort (high, not xhigh).
        let listed = [
            ("gemini-helium-low", "Gemini Helium (Low)"),
            ("gemini-helium-medium", "Gemini Helium (Medium)"),
            ("gemini-helium-high", "Gemini Helium (High)"),
            ("gemini-helium-xhigh", "Gemini Helium (XHigh)"),
        ]
        .map(|(id, label)| (id.to_owned(), label.to_owned()))
        .to_vec();
        let routes = collapse_antigravity_efforts(listed);
        assert_eq!(routes.len(), 1);
        let route = &routes[0];
        assert_eq!(route.id, "antigravity/gemini-helium-high");
        assert_eq!(route.provider, "antigravity");
        assert_eq!(route.effort_levels, ["low", "medium", "high", "xhigh"]);
    }

    #[test]
    fn chatgpt_picker_only_marks_models_listed_for_the_account() {
        let response: OpenAiModelsResponse = serde_json::from_value(json!({
            "models": [
                {"slug":"gpt-6-astra","display_name":"GPT-6 Astra","visibility":"list"},
                {"slug":"internal-preview","visibility":"hidden"},
                {"slug":"legacy-without-visibility"}
            ]
        }))
        .unwrap();
        let listed: Vec<_> = response
            .models
            .into_iter()
            .filter(|model| model.visibility.as_deref() == Some("list"))
            .collect();
        let listed = listed_model_ids(&listed);
        assert!(listed.contains("gpt-6-astra"));
        assert!(!listed.contains("internal-preview"));
        assert!(!listed.contains("legacy-without-visibility"));
    }

    #[test]
    fn account_routes_and_picker_add_only_tier_for_older_consumers() {
        let cases = [
            ("gpt-6.1-sol", "featured"),
            ("gpt-next-preview", "standard"),
            ("gpt-4o-mini", "legacy"),
            ("gpt-reserve", "internal"),
        ];
        let listed = cases.map(|(slug, _)| OpenAiListedModel {
            slug: slug.into(),
            display_name: None,
            visibility: None,
        });
        let routes = account_model_routes(&listed);
        let picker = super::super::model_picker::build(&routes, "", &[], &[]);
        let entries = picker[0]["models"].as_array().unwrap();
        assert_eq!(entries.len(), cases.len());
        for ((slug, tier), route) in cases.into_iter().zip(&routes) {
            let entry = super::super::model_picker::route_entry(route);
            assert_eq!(entry["tier"], tier);
            assert_eq!(entry["id"], format!("openai-chatgpt/{slug}"));
            assert_eq!(entry["model_id"], slug);
            assert!(entries.contains(&entry));
            // The pre-tier route type ignores the extra field. Re-encoding it
            // must preserve every original field, including effort choices.
            let old: ocean_providers::ModelRoute = serde_json::from_value(entry).unwrap();
            assert_eq!(json!(old), json!(route));
        }
    }

    #[test]
    fn account_labels_keep_variants_and_fall_back_to_exact_slugs() {
        let listed = [
            ("gpt-preview", Some(" GPT Preview (Fast) (API) (ChatGPT) ")),
            ("gpt-Blank", Some("  ")),
            ("gpt-missing", None),
        ]
        .map(|(slug, name)| OpenAiListedModel {
            slug: slug.into(),
            display_name: name.map(str::to_owned),
            visibility: Some("list".into()),
        });
        let routes = account_model_routes(&listed);
        for (route, label) in routes
            .iter()
            .zip(["GPT Preview (Fast)", "gpt-Blank", "gpt-missing"])
        {
            assert_eq!(route.label, label);
            assert_eq!(route.id, format!("openai-chatgpt/{}", route.model_id));
        }
    }

    #[test]
    fn account_catalog_builds_routable_dynamic_models_and_hides_refusals() {
        use ocean_providers::{
            account_key, ProviderEnv, ProviderId, RefusalObservation, RefusalStore, SecretString,
            UnreadyReason,
        };

        let dir = tempfile::tempdir().unwrap();
        let auth_file = dir.path().join("auth.json");
        std::fs::write(
            &auth_file,
            r#"{"openai-chatgpt":{"type":"oauth","access":"fixture"}}"#,
        )
        .unwrap();
        let env = ProviderEnv {
            auth_file: Some(auth_file),
            ..ProviderEnv::default()
        };
        let store = RefusalStore::in_config_dir(dir.path());
        let account = account_key(
            &ProviderId::OpenAiChatGpt,
            SecretString::new("fixture").as_ref(),
        );
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        store
            .record(
                &account,
                Some("gpt-next-preview"),
                Some(RefusalObservation {
                    reason: UnreadyReason::NoBalance,
                    ready_again_at: None,
                }),
                now,
            )
            .unwrap();

        let listed = ["gpt-next-preview", "gpt-next-general"].map(|slug| OpenAiListedModel {
            slug: slug.into(),
            display_name: Some(format!("{slug} (ChatGPT)")),
            visibility: Some("list".into()),
        });
        let mut routes = account_model_routes(&listed);
        assert_eq!(routes[0].id, "openai-chatgpt/gpt-next-preview");
        assert_eq!(routes[0].label, "gpt-next-preview");
        let current = routes[0].id.clone();
        let picker = catalog_picker(
            dir.path(),
            &env,
            &[],
            &current,
            &mut Vec::new(),
            &mut routes,
            &mut Default::default(),
        );
        assert_eq!(json!(routes[0])["unready_reason"], "no_balance");
        assert!(!routes[0].ready);
        assert_eq!(picker[0]["models"][0]["tier"], "standard");
        assert_eq!(
            picker[0]["models"],
            json!([super::super::model_picker::route_entry(&routes[1])])
        );
        assert!(routes[1].ready);
    }

    fn twin_sources(
        peer_url: &str,
        mesh_name: &str,
        digest: Option<&str>,
    ) -> (
        ocean_providers::ProviderEnv,
        Vec<ocean_providers::DiscoveredLocalModels>,
    ) {
        let direct_url = "http://STUDIO:80/proxy/v1/";
        let mut env = ocean_providers::ProviderEnv::default();
        env.vars.insert("OCEAN_PROVIDER".into(), "ollama".into());
        env.vars
            .insert("OCEAN_OLLAMA_BASE_URL".into(), direct_url.into());
        env.vars
            .insert("OCEAN_MESH_PEERS".into(), format!("desk={peer_url}"));
        let source = |provider: &str, url: &str, name: &str, digest: Option<&str>| {
            ocean_providers::DiscoveredLocalModels {
                provider: provider.into(),
                base_url: url.into(),
                reachable: true,
                models: vec![name.into()],
                ollama_tags: digest
                    .into_iter()
                    .map(|d| (name.into(), d.into()))
                    .collect(),
                ..Default::default()
            }
        };
        // Mesh first to exercise direct preference independently of discovery order.
        (
            env,
            vec![
                source("mesh", peer_url, mesh_name, digest),
                source("ollama", direct_url, "orca", Some("abc")),
            ],
        )
    }

    const PEER: &str = "http://studio/proxy/v1";

    fn project(
        env: &ocean_providers::ProviderEnv,
        sources: &[ocean_providers::DiscoveredLocalModels],
        current: &str,
    ) -> serde_json::Value {
        let dir = tempfile::tempdir().unwrap();
        let mut models = ocean_providers::configured_discovered_models(env, sources);
        let mut routes = ocean_providers::configured_discovered_routes(env, sources);
        let mut local = catalog_local(env, sources);
        let picker = catalog_picker(
            dir.path(),
            env,
            sources,
            current,
            &mut models,
            &mut routes,
            &mut local,
        );
        let models: Vec<_> = models
            .iter()
            .map(|m| with_local(env, &m.model.provider, &m.model.id, json!(m), &local))
            .collect();
        let routes: Vec<_> = routes
            .iter()
            .map(|r| with_local(env, &r.provider, &r.model_id, json!(r), &local))
            .collect();
        json!({"models": models, "routes": routes, "picker": picker})
    }

    #[tokio::test]
    async fn twins_prefer_direct_merge_state_and_keep_saved_mesh_selection() {
        use ocean_providers::{LocalModelState, LocalSelectionCheck};
        let (env, mut sources) = twin_sources(PEER, "orca-alias", Some("abc"));
        sources[0].local.insert(
            "orca-alias".into(),
            LocalModelState {
                loaded: Some(true),
                context_window: Some(65536),
                expires_at: Some("tomorrow".into()),
                vision: Some(true),
                ..Default::default()
            },
        );
        sources[1].local.insert(
            "orca".into(),
            LocalModelState {
                loaded: Some(false),
                size_bytes: Some(123),
                context_window: Some(4096),
                ..Default::default()
            },
        );
        let old = "mesh/orca-alias@desk";
        let catalog = project(&env, &sources, old);
        let expected = json!({"loaded":true,"context_window":65536,"size_bytes":123,
            "endpoint":"local","expires_at":"tomorrow","vision":true});
        for rows in [
            &catalog["models"],
            &catalog["routes"],
            &catalog["picker"][0]["models"],
        ] {
            assert_eq!(rows.as_array().unwrap().len(), 1);
            assert_eq!(rows[0]["provider"], "ollama");
            assert_eq!(rows[0]["local"], expected);
            assert_eq!(rows[0]["ready"], true);
            assert!(rows[0]["label"].is_string());
        }
        assert_eq!(catalog["models"][0]["id"], "orca");
        assert!(catalog["models"][0].get("model_id").is_none());
        assert_eq!(catalog["routes"][0]["id"], "ollama/orca");
        assert_eq!(catalog["routes"][0]["model_id"], "orca");
        assert_eq!(catalog["routes"][0]["aliases"], json!([old]));
        let mut picker_route = catalog["picker"][0]["models"][0].clone();
        assert_eq!(picker_route["tier"], "standard");
        picker_route.as_object_mut().unwrap().remove("tier");
        assert_eq!(picker_route, catalog["routes"][0]);
        assert_eq!(
            ocean_providers::check_local_selection(&env, old, &sources),
            LocalSelectionCheck::Served
        );
        // discovered_route_ids reads this uncollapsed list.
        let (_, routes) = discovered_local_entries(env, sources).await;
        assert!(routes.iter().any(|r| r.id == old));
        assert!(routes.iter().any(|r| r.id == "ollama/orca"));
    }

    #[test]
    fn the_image_setting_wins_over_what_the_server_said_in_every_list() {
        for on in [true, false] {
            let (mut env, mut sources) = twin_sources(PEER, "orca", Some("abc"));
            sources[1].local.entry("orca".into()).or_default().vision = Some(!on);
            assert_eq!(
                project(&env, &sources, "")["routes"][0]["local"]["vision"],
                !on
            );
            env.vars.insert(
                "OCEAN_LOCAL_VISION".into(),
                format!(r#"{{"ollama/orca":{on}}}"#),
            );
            let catalog = project(&env, &sources, "");
            for rows in [
                &catalog["models"],
                &catalog["routes"],
                &catalog["picker"][0]["models"],
            ] {
                assert_eq!(rows[0]["local"]["vision"], on);
            }
        }
    }

    #[test]
    fn twins_fall_back_to_canonical_names_and_keep_the_only_routable_bare_id() {
        let (mut env, sources) = twin_sources(
            "http://studio/proxy",
            "registry.ollama.ai/library/Orca:latest",
            None,
        );
        let catalog = project(&env, &sources, "");
        assert_eq!(catalog["routes"].as_array().unwrap().len(), 1);
        assert_eq!(catalog["routes"][0]["id"], "ollama/orca");
        env.vars.remove("OCEAN_PROVIDER");
        let catalog = project(&env, &sources, "");
        assert_eq!(catalog["models"].as_array().unwrap().len(), 1);
        assert_eq!(catalog["models"][0]["provider"], "mesh");
        assert_eq!(catalog["models"][0]["local"]["endpoint"], "desk");
    }

    #[test]
    fn twins_require_the_same_endpoint_and_compatible_weights_and_variant() {
        for (url, name, digest) in [
            ("http://other/proxy/v1", "orca", Some("abc")),
            ("http://studio:8080/proxy/v1", "orca", Some("abc")),
            ("http://studio/other/v1", "orca", Some("abc")),
            (PEER, "orca", Some("def")),
            (PEER, "orca:8b", None),
            (PEER, "owner/orca", None),
            (PEER, "orca:long", Some("abc")),
        ] {
            let (env, mut sources) = twin_sources(url, name, digest);
            if name == "orca:long" {
                sources[0].configured_contexts.insert(name.into(), 65536);
                sources[1].configured_contexts.insert("orca".into(), 4096);
            }
            let catalog = project(&env, &sources, "");
            for rows in [
                &catalog["models"],
                &catalog["routes"],
                &catalog["picker"][0]["models"],
            ] {
                assert_eq!(rows.as_array().unwrap().len(), 2, "{url} {name} {digest:?}");
            }
        }
    }

    #[test]
    fn picker_entries_carry_local_state_and_endpoint_but_hosted_entries_do_not() {
        use ocean_providers::{LocalModelState, ModelRoute, ProviderEnv};

        let dir = tempfile::tempdir().unwrap();
        let mut routes: Vec<_> = [
            ("ollama", "qwen:27b"),
            ("mesh", "qwen:27b@studio"),
            ("mesh", "qwen:27b@studio-fast"),
            ("llama-cpp", "llama"),
            ("openai-compatible", "compatible"),
            ("openai", "gpt-6"),
        ]
        .into_iter()
        .map(|(provider, id)| ModelRoute {
            id: format!("{provider}/{id}"),
            model_id: id.into(),
            provider: provider.into(),
            label: format!("{provider} {id}"),
            ready: true,
            unready: Default::default(),
            effort_levels: Vec::new(),
            aliases: Vec::new(),
        })
        .collect();
        let loaded = LocalModelState {
            loaded: Some(true),
            size_bytes: Some(36_000_000_000),
            context_window: Some(1_048_576),
            expires_at: Some("2026-12-14T12:00:00Z".into()),
            ..Default::default()
        };
        let mut local = std::collections::HashMap::from([
            ("ollama/qwen:27b".into(), loaded.clone()),
            ("mesh/qwen:27b@studio".into(), loaded.clone()),
            (
                "mesh/qwen:27b@studio-fast".into(),
                LocalModelState {
                    loaded: Some(false),
                    ..Default::default()
                },
            ),
        ]);
        let picker = catalog_picker(
            dir.path(),
            &ProviderEnv::default(),
            &[],
            "",
            &mut Vec::new(),
            &mut routes,
            &mut local,
        );
        let entries: Vec<_> = picker
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|group| group["models"].as_array().unwrap())
            .collect();
        assert_eq!(entries.len(), routes.len());
        for entry in entries {
            let id = entry["model_id"].as_str().unwrap();
            let provider = entry["provider"].as_str().unwrap();
            if provider == "openai" {
                assert!(entry.get("local").is_none());
                continue;
            }
            let endpoint = id.rsplit_once('@').map_or("local", |(_, peer)| peer);
            assert_eq!(entry["local"]["endpoint"], endpoint);
            let mut expected = local
                .get(&format!("{provider}/{id}"))
                .cloned()
                .unwrap_or_default();
            expected.endpoint = Some(endpoint.into());
            assert_eq!(entry["local"], json!(expected));
            // Every surface carries exactly the same local block.
            assert_eq!(
                entry["local"],
                with_local(&ProviderEnv::default(), provider, id, json!({}), &local)["local"]
            );
        }
    }

    #[test]
    fn invalid_catalog_slugs_are_not_selectable_routes() {
        assert!(valid_chatgpt_slug("gpt-6.1-sol"));
        assert!(!valid_chatgpt_slug("../other-provider"));
        assert!(!valid_chatgpt_slug(""));
    }
}
