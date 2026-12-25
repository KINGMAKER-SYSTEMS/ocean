//! The model picker every client shows, built once here from `GET /v1/models`'
//! routes so the TUI, Surface and AgentsWorld cannot drift apart.
//!
//! A route is offered only when it can run: its provider is set up on this
//! daemon (`ready`), and for local endpoints the server currently lists it.
//! Within one provider an older version of a model line is hidden when a newer
//! one is offered (`glm-5.3` once `glm-5.4` is there). Entries are grouped by
//! provider, local models first, and never repeated.
//!
//! Operator overrides, both comma-separated route ids (`provider/model`):
//!
//! - `OCEAN_PICKER_SHOW` keeps an older version visible.
//! - `OCEAN_PICKER_HIDE` hides a route; `provider/*` hides a whole provider.
//!
//! The current default is always kept, so the picker shows what is running.
//! Hidden routes stay selectable by id; the picker only stops offering them.

use ocean_providers::{model_facts, ModelRoute};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

pub(super) const SHOW_ENV: &str = "OCEAN_PICKER_SHOW";
pub(super) const HIDE_ENV: &str = "OCEAN_PICKER_HIDE";

const LOCAL_PROVIDERS: [&str; 4] = ["ollama", "llama-cpp", "openai-compatible", "mesh"];
const LOCAL_GROUP: &str = "Local";

/// Display name of a provider's group, in picker order. Unknown providers sort
/// after the known ones under their own id.
const GROUPS: &[(&str, &str)] = &[
    ("claude-code", "Claude"),
    ("anthropic", "Anthropic"),
    ("openai-chatgpt", "ChatGPT"),
    ("openai-codex", "Codex"),
    ("openai", "OpenAI"),
    ("google", "Gemini"),
    ("antigravity", "Antigravity"),
    ("grok", "Grok"),
    ("xai", "xAI"),
    ("cursor", "Cursor"),
    ("glm", "GLM"),
    ("kimi-coding", "Kimi"),
    ("kimi", "Moonshot"),
    ("deepseek", "DeepSeek"),
    ("minimax", "MiniMax"),
    ("openrouter", "OpenRouter"),
];

fn is_local(provider: &str) -> bool {
    LOCAL_PROVIDERS.contains(&provider)
}

/// What a person calls the provider.
pub(super) fn provider_name(provider: &str) -> String {
    group_of(provider).1
}

/// (order, display name) of the group a provider's models go in.
fn group_of(provider: &str) -> (usize, String) {
    if is_local(provider) {
        return (0, LOCAL_GROUP.into());
    }
    match GROUPS.iter().position(|(id, _)| *id == provider) {
        Some(i) => (i + 1, GROUPS[i].1.into()),
        None => (GROUPS.len() + 1, provider.into()),
    }
}

/// `(line, version)` of a model id: the first run of digits is the version and
/// the rest of the id is the line, so `glm-5.3-flash` is `("glm-#-flash", [5, 3])`.
/// Ids without a number have no line and are never hidden as older.
pub(super) fn line_of(model_id: &str) -> Option<(String, Vec<u32>)> {
    let bytes = model_id.as_bytes();
    let start = bytes.iter().position(u8::is_ascii_digit)?;
    let mut end = start;
    while end < bytes.len() {
        let c = bytes[end];
        let joins_digits = (c == b'.' || c == b'-')
            && bytes.get(end + 1).is_some_and(u8::is_ascii_digit)
            && end > start;
        if c.is_ascii_digit() || joins_digits {
            end += 1;
        } else {
            break;
        }
    }
    let version = model_id[start..end]
        .split(['.', '-'])
        .filter_map(|part| part.parse().ok())
        .collect();
    let line = format!("{}#{}", &model_id[..start], &model_id[end..]).to_lowercase();
    Some((line, version))
}

/// Route ids from a comma-separated override variable.
pub(super) fn id_list(value: Option<&str>) -> Vec<String> {
    value
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect()
}

fn hidden(route: &ModelRoute, hide: &[String]) -> bool {
    hide.iter().any(|rule| {
        rule == &route.id
            || rule
                .strip_suffix("/*")
                .is_some_and(|provider| provider == route.provider)
    })
}

/// Shared wire shape for the full catalog and the grouped picker.
pub(super) fn route_entry(route: &ModelRoute) -> Value {
    let mut entry = json!(route);
    entry["tier"] = json!(route.tier());
    // What a local model can do depends on its server: see the row's `local`.
    if !is_local(&route.provider) {
        entry["facts"] = json!(model_facts(&route.provider, &route.model_id));
    }
    entry
}

/// The grouped picker. `current` is the daemon's default route, kept even when
/// it would otherwise be hidden as older.
pub(super) fn build(
    routes: &[ModelRoute],
    current: &str,
    show: &[String],
    hide: &[String],
) -> Value {
    let mut seen = HashSet::new();
    let offered: Vec<&ModelRoute> = routes
        .iter()
        .filter(|route| route.ready && !hidden(route, hide))
        .filter(|route| seen.insert(route.id.clone()))
        .collect();

    // Newest version of each (provider, line) among offered cloud routes.
    let mut newest: BTreeMap<(&str, String), Vec<u32>> = BTreeMap::new();
    for route in offered.iter().filter(|route| !is_local(&route.provider)) {
        if let Some((line, version)) = line_of(&route.model_id) {
            let best = newest.entry((route.provider.as_str(), line)).or_default();
            if version > *best {
                *best = version;
            }
        }
    }
    let older = |route: &ModelRoute| {
        !is_local(&route.provider)
            && line_of(&route.model_id).is_some_and(|(line, version)| {
                newest
                    .get(&(route.provider.as_str(), line))
                    .is_some_and(|best| version < *best)
            })
    };

    let mut groups: BTreeMap<(usize, String), Vec<&ModelRoute>> = BTreeMap::new();
    let mut labels = HashSet::new();
    for route in offered {
        let keep = route.id == current || show.contains(&route.id) || !older(route);
        // Two routes of one provider under one label are the same model to a
        // reader (a configured tag and its discovered digest, say): show one.
        if keep && labels.insert((route.provider.clone(), route.label.clone())) {
            groups
                .entry(group_of(&route.provider))
                .or_default()
                .push(route);
        }
    }
    let groups: Vec<Value> = groups
        .into_iter()
        .map(|((_, name), mut models)| {
            if name == LOCAL_GROUP {
                models.sort_by_key(|model| model.label.to_lowercase());
            }
            let models: Vec<_> = models.into_iter().map(route_entry).collect();
            json!({ "group": name, "models": models })
        })
        .collect();
    json!(groups)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_list_returns_empty_for_missing_or_empty_input() {
        assert!(id_list(None).is_empty());
        assert!(id_list(Some("")).is_empty());
    }

    #[test]
    fn id_list_trims_each_id() {
        assert_eq!(id_list(Some(" a/b , c/* ")), ["a/b", "c/*"]);
    }

    #[test]
    fn id_list_drops_empty_segments() {
        assert_eq!(id_list(Some("a,,b, ,")), ["a", "b"]);
    }

    #[test]
    fn id_list_preserves_order_and_duplicates() {
        assert_eq!(id_list(Some("z,a,z,b")), ["z", "a", "z", "b"]);
    }

    fn route(provider: &str, model: &str, label: &str, ready: bool) -> ModelRoute {
        ModelRoute {
            id: format!("{provider}/{model}"),
            model_id: model.into(),
            provider: provider.into(),
            label: label.into(),
            ready,
            unready: Default::default(),
            effort_levels: Vec::new(),
            aliases: Vec::new(),
        }
    }

    fn ids(picker: &Value) -> Vec<(String, Vec<String>)> {
        picker
            .as_array()
            .unwrap()
            .iter()
            .map(|group| {
                (
                    group["group"].as_str().unwrap().to_owned(),
                    group["models"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|m| m["id"].as_str().unwrap().to_owned())
                        .collect(),
                )
            })
            .collect()
    }

    #[test]
    fn local_providers_share_the_first_group() {
        for provider in LOCAL_PROVIDERS {
            assert!(is_local(provider), "{provider} should be local");
            assert_eq!(group_of(provider), (0, "Local".into()), "{provider}");
        }
    }

    #[test]
    fn known_remote_providers_follow_group_order() {
        for (index, &(provider, name)) in GROUPS.iter().enumerate() {
            assert_eq!(group_of(provider), (index + 1, name.into()), "{provider}");
        }
    }

    #[test]
    fn unknown_provider_uses_its_own_name_in_the_last_group() {
        let provider = "zzz-unknown";
        assert!(!is_local(provider));
        assert_eq!(group_of(provider), (GROUPS.len() + 1, provider.into()));
    }

    #[test]
    fn identical_model_labels_survive_in_distinct_provider_groups() {
        let cases = [
            (
                "claude-code",
                "Claude",
                "claude-opus-5-5",
                "Claude Opus 5.5",
            ),
            (
                "anthropic",
                "Anthropic",
                "claude-opus-5-5",
                "Claude Opus 5.5",
            ),
            ("openai-chatgpt", "ChatGPT", "gpt-6.1-sol", "GPT-6.1 Sol"),
            ("openai-codex", "Codex", "gpt-6.1-sol", "GPT-6.1 Sol"),
            ("openai", "OpenAI", "gpt-6.1-sol", "GPT-6.1 Sol"),
            ("grok", "Grok", "grok-4.7", "Grok 4.7"),
            ("xai", "xAI", "grok-4.7", "Grok 4.7"),
            ("glm", "GLM", "glm-5.4", "GLM 5.4"),
            ("kimi-coding", "Kimi", "k3.1-pro", "Kimi K3.1 Pro"),
            ("kimi", "Moonshot", "kimi-k3.1-pro", "Kimi K3.1 Pro"),
        ];
        let routes = cases.map(|(provider, _, model, label)| route(provider, model, label, true));
        assert_eq!(
            ids(&build(&routes, "", &[], &[])),
            cases.map(|(provider, heading, model, _)| (
                heading.into(),
                vec![format!("{provider}/{model}")]
            ))
        );
    }

    #[test]
    fn a_hosted_row_carries_the_facts_of_its_model() {
        let row = |provider, model| route_entry(&route(provider, model, "", true));
        let price = ocean_providers::model_facts("claude-code", "claude-opus-5-6").price;
        assert_eq!(
            row("claude-code", "claude-opus-5-6")["facts"],
            json!({
                "context_window": 1_000_000,
                "max_output_tokens": 128_000,
                "images": true,
                "cache": "marked",
                "price": {"input": 4.0, "cached_input": 0.2, "cache_write": 5.0, "output": 20.0,
                    "source": price.unwrap().source}
            })
        );
        assert_eq!(
            row("deepseek", "deepseek-v9")["facts"]["price"],
            json!(null)
        );
        for provider in LOCAL_PROVIDERS {
            assert_eq!(row(provider, "any").get("facts"), None, "{provider}");
        }
    }

    #[test]
    fn lines_and_versions() {
        assert_eq!(
            line_of("glm-5.3-flash"),
            Some(("glm-#-flash".into(), vec![5, 3]))
        );
        assert_eq!(
            line_of("claude-opus-5-5"),
            Some(("claude-opus-#".into(), vec![5, 5]))
        );
        assert_eq!(line_of("gpt-6-sol"), Some(("gpt-#-sol".into(), vec![6])));
        assert_eq!(
            line_of("MiniMax-M3.1-Flash"),
            Some(("minimax-m#-flash".into(), vec![3, 1]))
        );
        assert_eq!(line_of("auto"), None);
    }

    #[test]
    fn offers_only_ready_newest_routes_grouped_local_first() {
        let routes = vec![
            route("glm", "glm-5.4", "GLM 5.4", true),
            route("glm", "glm-5.3", "GLM 5.3", true),
            route("glm", "glm-5.3-flash", "GLM 5.3 Flash", true),
            route("glm", "glm-4.5-flash", "GLM 4.5 Flash", true),
            route("claude-code", "claude-fable-5-2", "Claude Fable 5.2", true),
            route("claude-code", "claude-fable-5-1", "Claude Fable 5.1", true),
            route("claude-code", "claude-opus-5-5", "Claude Opus 5.5", true),
            route("anthropic", "claude-opus-5-5", "Claude Opus 5.5", false),
            route("ollama", "qwen4:35b", "qwen4 · 35b · Studio", true),
            route(
                "openai-compatible",
                "qwen4-fast",
                "qwen4 · Studio-fast",
                true,
            ),
        ];
        let picker = build(&routes, "glm/glm-5.4", &[], &[]);
        assert_eq!(
            ids(&picker),
            vec![
                (
                    "Local".into(),
                    vec![
                        "ollama/qwen4:35b".into(),
                        "openai-compatible/qwen4-fast".into()
                    ]
                ),
                (
                    "Claude".into(),
                    vec![
                        "claude-code/claude-fable-5-2".into(),
                        "claude-code/claude-opus-5-5".into()
                    ]
                ),
                (
                    "GLM".into(),
                    vec!["glm/glm-5.4".into(), "glm/glm-5.3-flash".into()]
                ),
            ]
        );
    }

    #[test]
    fn current_and_shown_routes_stay_and_hide_rules_apply() {
        let routes = vec![
            route("glm", "glm-5.4", "GLM 5.4", true),
            route("glm", "glm-5.3", "GLM 5.3", true),
            route("glm", "glm-5.2", "GLM 5.2", true),
            route("kimi", "kimi-k3", "Kimi K3", true),
            route("deepseek", "deepseek-v4-pro", "DeepSeek V4 Pro", true),
        ];
        let show = vec!["glm/glm-5.2".to_owned()];
        let hide = vec!["kimi/*".to_owned(), "deepseek/deepseek-v4-pro".to_owned()];
        let picker = build(&routes, "glm/glm-5.3", &show, &hide);
        assert_eq!(picker[0]["models"][0]["tier"], "featured");
        assert_eq!(picker[0]["models"][1]["tier"], "standard");
        assert_eq!(picker[0]["models"][2]["tier"], "legacy");
        assert_eq!(
            ids(&picker),
            vec![(
                "GLM".into(),
                vec![
                    "glm/glm-5.4".into(),
                    "glm/glm-5.3".into(),
                    "glm/glm-5.2".into()
                ]
            )]
        );
    }

    #[test]
    fn repeated_routes_and_labels_appear_once() {
        let routes = vec![
            route("ollama", "qwen4:35b", "Qwen4 35B · Studio", true),
            route("ollama", "qwen4:35b", "Qwen4 35B · Studio", true),
            route("ollama", "qwen4:latest", "Qwen4 35B · Studio", true),
        ];
        assert_eq!(
            ids(&build(&routes, "", &[], &[])),
            vec![("Local".into(), vec!["ollama/qwen4:35b".into()])]
        );
    }
}
