//! One composer disclosure for the next turn's model and reasoning effort.
use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::daemon::{Daemon, ModelInfo};

fn matches_model(model: &ModelInfo, id: &str) -> bool {
    model.id == id || model.aliases.iter().any(|alias| alias == id)
}

fn choice_id(models: &[ModelInfo], id: &str) -> String {
    models
        .iter()
        .find(|model| matches_model(model, id))
        .map(|model| model.id.clone())
        .unwrap_or_else(|| id.into())
}

fn model_label(models: &[ModelInfo], id: &str) -> String {
    models
        .iter()
        .find(|model| matches_model(model, id))
        .map(|model| {
            if model.label.is_empty() {
                id.to_owned()
            } else {
                model.label.clone()
            }
        })
        .unwrap_or_else(|| {
            if id.is_empty() {
                "Default model".into()
            } else {
                id.into()
            }
        })
}

fn effort_levels(id: &str) -> &'static [&'static str] {
    let id = id.split_once('/').map_or(id, |(_, model)| model);
    if matches!(
        id,
        "gpt-6-astra"
            | "gpt-6.1-sol"
            | "claude-fable-5-2"
            | "claude-fable-5-1"
            | "claude-opus-5-6"
            | "claude-sonnet-5-6"
            | "claude-opus-5-5"
    ) {
        &["low", "medium", "high", "xhigh"]
    } else if id.starts_with("gpt-6")
        || id.starts_with("gpt-5.6")
        || id.starts_with("claude-opus-5")
        || id.starts_with("claude-sonnet-5")
    {
        &["off", "low", "medium", "high", "xhigh"]
    } else {
        &["off", "minimal", "low", "medium", "high", "xhigh"]
    }
}

fn available_efforts(models: &[ModelInfo], id: &str) -> Vec<String> {
    models
        .iter()
        .find(|model| matches_model(model, id))
        .and_then(|model| model.effort_levels.clone())
        .unwrap_or_else(|| {
            effort_levels(id)
                .iter()
                .map(|level| (*level).into())
                .collect()
        })
}

fn model_choices(picker: &[ModelInfo], catalog: &[ModelInfo], show_all: bool) -> Vec<ModelInfo> {
    let source = if show_all { catalog } else { picker };
    let mut seen = std::collections::HashSet::new();
    let mut models: Vec<_> = source
        .iter()
        .filter(|model| {
            let visible = match &model.local {
                Some(local) => local.loaded == Some(true),
                None => !matches!(model.tier.as_deref(), Some("legacy" | "internal")),
            };
            (show_all || (model.ready != Some(false) && visible)) && seen.insert(&model.id)
        })
        .cloned()
        .collect();
    // The daemon's picker arrives already grouped and ordered.
    if models.iter().any(|model| !model.group.is_empty()) {
        return models;
    }
    models.sort_by(|a, b| {
        (a.ready == Some(false), &a.provider).cmp(&(b.ready == Some(false), &b.provider))
    });
    models
}

/// Consecutive runs of one heading: the daemon picker's groups, or the
/// provider id for an older daemon's flat route list.
fn model_groups(models: Vec<ModelInfo>) -> Vec<(String, Vec<ModelInfo>)> {
    let mut groups: Vec<(String, Vec<ModelInfo>)> = Vec::new();
    for model in models {
        let heading = if model.group.is_empty() {
            model.provider.clone()
        } else {
            model.group.clone()
        };
        match groups.last_mut() {
            Some((last, members)) if *last == heading => members.push(model),
            _ => groups.push((heading, vec![model])),
        }
    }
    groups
}

/// The live catalog entry for a rendered option id, falling back to the
/// mount-time snapshot when the id is (about to be) diffed out.
fn current_entry<'a>(models: &'a [ModelInfo], id: &str, fallback: &'a ModelInfo) -> &'a ModelInfo {
    models
        .iter()
        .find(|model| model.id == id)
        .unwrap_or(fallback)
}

fn option_unavailable(models: &[ModelInfo], id: &str, fallback: &ModelInfo) -> bool {
    current_entry(models, id, fallback).ready == Some(false)
}

fn option_text(models: &[ModelInfo], id: &str, fallback: &ModelInfo) -> String {
    let model = current_entry(models, id, fallback);
    let mut label = if model.label.is_empty() {
        id.to_owned()
    } else {
        model.label.clone()
    };
    if model.local.as_ref().and_then(|local| local.vision) == Some(true) {
        label.push_str(" · vision");
    }
    if model.ready == Some(false) {
        format!("{label} · connect {}", model.provider)
    } else {
        label
    }
}

/// Native startup intent is available before the daemon's model API exists.
/// Once connected, the ordinary composer control below owns model selection.
#[component]
pub fn NativeStartup(
    status: RwSignal<Option<crate::host::DaemonStatus>>,
    #[prop(optional)] compact: bool,
) -> impl IntoView {
    let setup = RwSignal::new(None::<crate::host::DaemonSetup>);
    let selected = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let pending = RwSignal::new(false);
    let attempted = RwSignal::new(false);
    let starting = move || {
        status
            .get()
            .is_some_and(|status| status.state == "starting")
    };
    let busy = move || pending.get() || starting();
    wasm_bindgen_futures::spawn_local(async move {
        match crate::host::daemon_setup().await {
            Ok(Some(value)) => {
                let _ = selected.try_set(value.selected.clone().unwrap_or_default());
                let _ = setup.try_set(Some(value));
            }
            Ok(None) => {}
            Err(message) => {
                let _ = error.try_set(Some(message));
            }
        }
    });
    Effect::new(move |_| {
        if starting() {
            attempted.set(true);
        }
        if attempted.get()
            && !pending.get()
            && status
                .get()
                .is_some_and(|status| matches!(status.state.as_str(), "stopped" | "unreachable"))
        {
            error.set(Some("Ocean couldn't start.".into()));
        }
    });
    view! {
        <section class="ocean-startup" class:ocean-startup--compact=compact aria-label="Ocean startup">
            <form class="ocean-startup__form" on:submit=move |event| {
                event.prevent_default();
                if busy() || setup.get_untracked().is_none() { return; }
                let model = if setup.get_untracked().is_some_and(|value| value.needs_model) {
                    selected.get_untracked()
                } else { String::new() };
                if setup.get_untracked().is_some_and(|value| value.needs_model) && model.is_empty() { return; }
                error.set(None);
                pending.set(true);
                attempted.set(false);
                wasm_bindgen_futures::spawn_local(async move {
                    if let Err(message) = crate::host::daemon_start_with_model((!model.is_empty()).then_some(model)).await {
                        let _ = error.try_set(Some(message));
                        let _ = attempted.try_set(false);
                    }
                    let _ = pending.try_set(false);
                });
            }>
                <Show when=move || !compact>
                    <h2>{move || if starting() { "Opening Ocean…" } else { "Open Ocean" }}</h2>
                </Show>
                <Show when=move || setup.get().is_some_and(|value| value.needs_model)>
                    <label class="ocean-startup__field">
                        <span>"Initial model"</span>
                        <select required disabled=busy prop:value=move || selected.get()
                            on:change=move |event| selected.set(event_target_value(&event))>
                            <option value="" disabled>"Choose a model"</option>
                            <For each=move || setup.get().map(|value| value.models).unwrap_or_default()
                                key=|model| model.id.clone() children=move |model| {
                                view! { <option value=model.id>{model.label}</option> }
                            } />
                        </select>
                    </label>
                </Show>
                <button type="submit" class="ocean-startup__start" disabled=move || busy() || setup.get().is_none()
                    || (setup.get().is_some_and(|value| value.needs_model) && selected.get().is_empty())>
                    {move || if busy() { "Opening…" } else { "Start Ocean" }}
                </button>
                <Show when=move || error.get().is_some()>
                    <p class="ocean-startup__error" role="alert">{move || error.get()}</p>
                </Show>
            </form>
        </section>
    }
}

#[component]
pub fn ModelControl(daemon: Daemon) -> impl IntoView {
    let picker = daemon.models;
    let catalog = daemon.model_catalog;
    let show_all = RwSignal::new(false);
    let models = Memo::new(move |_| {
        picker.with(|picker| catalog.with(|catalog| model_choices(picker, catalog, show_all.get())))
    });
    let current = daemon.default_model;
    let selected = daemon.model_override;
    let selected_id = Memo::new(move |_| {
        models.with(|choices| choice_id(choices, &selected.get().unwrap_or_default()))
    });
    let effort = daemon.thinking_level;
    let daemon = StoredValue::new(daemon);
    let effective_id = move || {
        selected
            .get()
            .unwrap_or_else(|| current.get().unwrap_or_default())
    };
    view! {
        <details class="ocean-model-control" on:toggle=move |event: web_sys::Event| {
            if event.current_target().and_then(|target| target.dyn_into::<web_sys::Element>().ok())
                .is_some_and(|details| details.has_attribute("open")) {
                daemon.with_value(|daemon| daemon.fetch_models());
            }
        } on:keydown=move |event| {
            if event.key() == "Escape" {
                if let Some(target) = event.target().and_then(|target| target.dyn_into::<web_sys::Element>().ok()) {
                    if let Ok(Some(details)) = target.closest("details") {
                        if !details.has_attribute("open") { return; }
                        event.stop_propagation();
                        let _ = details.remove_attribute("open");
                        if let Ok(Some(summary)) = details.query_selector("summary") {
                            if let Ok(summary) = summary.dyn_into::<web_sys::HtmlElement>() { let _ = summary.focus(); }
                        }
                    }
                }
            }
        }>
            <summary class="ocean-model-control__trigger" aria-label="Model and effort">
                <span class="ocean-model-control__name">{move || model_label(&catalog.get(), &effective_id())}</span>
                <span class="ocean-model-control__effort">{move || effort.get().unwrap_or_else(|| "default".into())}</span>
                <span class="ocean-model-control__chevron" aria-hidden="true">"⌄"</span>
            </summary>
            <div class="ocean-model-control__panel">
                <label class="ocean-model-control__field">
                    <span>"Model"</span>
                    <select aria-label="Model for next turn" prop:value=move || selected_id.get()
                        on:change=move |event| {
                            let id = event_target_value(&event);
                            let effective = if id.is_empty() { current.get_untracked().unwrap_or_default() } else { id.clone() };
                            daemon.with_value(|daemon| {
                                if effort.get_untracked().is_some_and(|level| !available_efforts(&catalog.get_untracked(), &effective).contains(&level)) {
                                    daemon.set_thinking_level(None);
                                }
                                daemon.set_model_override((!id.is_empty()).then_some(id));
                            });
                        }>
                        <option value="" prop:selected=move || selected.get().is_none()>"Default model"</option>
                        <Show when=move || selected.get().is_some_and(|id| !models.with(|choices| choices.iter().any(|model| matches_model(model, &id))))>
                            <option prop:value=move || selected.get().unwrap_or_default() prop:selected=true
                                disabled=move || selected.get().is_some_and(|id| catalog.with(|entries| entries.iter().any(|m| matches_model(m, &id) && m.ready == Some(false))))>
                                {move || model_label(&catalog.get(), &selected.get().unwrap_or_default())}
                            </option>
                        </Show>
                        <For each=move || model_groups(models.get()) key=|(group, ids)| (group.clone(), ids.iter().map(|m| m.id.clone()).collect::<Vec<_>>()) children=move |(group, members)| view! {
                        <optgroup label=group>
                        <For each=move || members.clone() key=|model| model.id.clone() children=move |model| {
                            // `<For>` never re-runs `children` for a key it has
                            // already seen, so keying by id alone froze each
                            // option's label/readiness at first paint: a same-id
                            // catalog refresh (fetch_models after login or model
                            // swap) flipped `ready` without re-rendering the row.
                            // The row body therefore re-reads the live catalog
                            // entry from the `models` signal; the captured
                            // `model` is only the mount-time fallback.
                            let id = model.id.clone();
                            let disabled_id = id.clone();
                            let option_id = id.clone();
                            let text_id = id.clone();
                            let mount = model.clone();
                            view! {
                                <option value=id.clone()
                                    disabled=move || models.with(|choices| option_unavailable(choices, &disabled_id, &mount))
                                    prop:selected=move || selected_id.get() == option_id>
                                    {move || models.with(|choices| option_text(choices, &text_id, &model))}
                                </option>
                            }
                        } />
                        </optgroup>
                        } />
                    </select>
                </label>
                <label class="ocean-model-control__toggle">
                    <input type="checkbox" prop:checked=move || show_all.get()
                        on:change=move |event| show_all.set(event_target_checked(&event)) />
                    <span>"Show all models"</span>
                </label>
                <label class="ocean-model-control__field">
                    <span>"Effort"</span>
                    <select aria-label="Reasoning effort" prop:value=move || effort.get().unwrap_or_default()
                        on:change=move |event| {
                            let value = event_target_value(&event);
                            daemon.with_value(|daemon| daemon.set_thinking_level((!value.is_empty()).then_some(value)));
                        }>
                        <option value="" prop:selected=move || effort.get().is_none()>"Default"</option>
                        <Show when=move || effort.get().is_some_and(|level| !available_efforts(&catalog.get(), &effective_id()).contains(&level))>
                            <option prop:value=move || effort.get().unwrap_or_default() prop:selected=true>
                                {move || effort.get().unwrap_or_default()}
                            </option>
                        </Show>
                        <For each=move || available_efforts(&catalog.get(), &effective_id()) key=|level| level.clone() children=move |level| {
                            let value = level.clone();
                            let selected_level = level.clone();
                            view! { <option value=value prop:selected=move || effort.get().as_deref() == Some(selected_level.as_str())>{level}</option> }
                        } />
                    </select>
                </label>
            </div>
        </details>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_always_thinking_models_do_not_offer_off_or_minimal() {
        for id in [
            "gpt-6-astra",
            "gpt-6.1-sol",
            "claude-fable-5-1",
            "claude-opus-5-5",
        ] {
            assert!(!effort_levels(id).contains(&"off"));
            assert!(!effort_levels(id).contains(&"minimal"));
            assert!(effort_levels(id).contains(&"xhigh"));
        }
        assert!(effort_levels("gpt-6-luna").contains(&"off"));
    }

    #[test]
    fn matches_model_accepts_exact_id_and_aliases_only() {
        let model: ModelInfo = serde_json::from_value(serde_json::json!({
            "id": "claude-code/claude-opus-5-5",
            "aliases": ["claude-opus-5-5", "opus"]
        }))
        .unwrap();
        assert!(matches_model(&model, "claude-code/claude-opus-5-5"));
        assert!(matches_model(&model, "claude-opus-5-5"));
        assert!(matches_model(&model, "opus"));
        assert!(!matches_model(&model, "claude-code/claude-sonnet-5-5"));
        assert!(!matches_model(&model, "CLAUDE-CODE/CLAUDE-OPUS-5-5"));
        assert!(!matches_model(&model, "Opus"));

        let bare: ModelInfo = serde_json::from_value(serde_json::json!({
            "id": "gpt-6-luna"
        }))
        .unwrap();
        assert!(bare.aliases.is_empty());
        assert!(matches_model(&bare, "gpt-6-luna"));
        assert!(!matches_model(&bare, "gpt-6.1-luna"));
    }

    #[test]
    fn daemon_picker_order_and_headings_are_kept() {
        let models: Vec<ModelInfo> = serde_json::from_value(serde_json::json!([
            {"id":"ollama/qwen4", "provider":"ollama", "label":"qwen4", "ready":true, "group":"Local"},
            {"id":"openai-compatible/qwen4-fast", "provider":"openai-compatible", "label":"fast", "ready":true, "group":"Local"},
            {"id":"claude-code/claude-opus-5-5", "provider":"claude-code", "label":"Opus", "ready":true, "group":"Claude"}
        ]))
        .unwrap();
        let groups: Vec<_> = model_groups(model_choices(&models, &[], false))
            .into_iter()
            .map(|(group, members)| (group, members.into_iter().map(|m| m.id).collect::<Vec<_>>()))
            .collect();
        assert_eq!(
            groups,
            [
                (
                    "Local".to_string(),
                    vec![
                        "ollama/qwen4".to_string(),
                        "openai-compatible/qwen4-fast".to_string()
                    ]
                ),
                (
                    "Claude".to_string(),
                    vec!["claude-code/claude-opus-5-5".to_string()]
                ),
            ]
        );
    }

    #[test]
    fn show_all_round_trip_keeps_selection_metadata_and_unique_routes() {
        let catalog: Vec<ModelInfo> = serde_json::from_value(serde_json::json!([
            {"id":"featured", "tier":"featured", "ready":true},
            {"id":"standard", "tier":"standard"},
            {"id":"old-daemon"},
            {"id":"unknown", "tier":"future"},
            {"id":"warm", "tier":"legacy", "local":{"loaded":true}},
            {"id":"cold", "tier":"featured", "local":{"loaded":false}},
            {"id":"offline", "ready":false, "local":{"loaded":true}},
            {"id":"legacy", "tier":"legacy", "aliases":["saved"], "effort_levels":["max"]},
            {"id":"internal", "tier":"internal"},
            {"id":"standard"},
            {"id":"route-only"}
        ]))
        .unwrap();
        let picker = &catalog[..10];
        let ids = |models: &[ModelInfo]| models.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        let initial = model_choices(picker, &catalog, false);
        assert_eq!(
            ids(&initial),
            ["featured", "standard", "old-daemon", "unknown", "warm"]
        );
        let all = model_choices(picker, &catalog, true);
        assert_eq!(
            ids(&all),
            [
                "featured",
                "standard",
                "old-daemon",
                "unknown",
                "warm",
                "cold",
                "legacy",
                "internal",
                "route-only",
                "offline"
            ]
        );
        assert!(option_unavailable(&all, "offline", &all[0]));
        assert!(!option_unavailable(&all, "cold", &all[0]));
        assert_eq!(choice_id(&all, "saved"), "legacy");
        assert_eq!(model_choices(picker, &catalog, false), initial);
        assert_eq!(available_efforts(&catalog, "saved"), ["max"]);
        assert!(model_choices(&[], &catalog, false).is_empty());
        assert_eq!(model_choices(&[], &catalog, true), all);
    }

    #[test]
    fn readiness_orders_connected_routes_first_and_retains_catalog_order() {
        let models: Vec<ModelInfo> = serde_json::from_value(serde_json::json!([
            {"id":"disconnected", "provider":"anthropic", "label":"A", "ready":false},
            {"id":"latest", "provider":"openai-codex", "label":"Z", "ready":true},
            {"id":"older", "provider":"openai-codex", "label":"A", "ready":true},
            {"id":"legacy-daemon", "provider":"deepseek", "label":"D"}
        ]))
        .unwrap();
        let ids: Vec<_> = model_choices(&[], &models, true)
            .into_iter()
            .map(|model| model.id)
            .collect();
        assert_eq!(ids, ["legacy-daemon", "latest", "older", "disconnected"]);
    }

    #[test]
    fn daemon_effort_metadata_controls_max_and_old_daemons_remain_compatible() {
        let models: Vec<ModelInfo> = serde_json::from_value(serde_json::json!([
            {"id":"gpt-6.1-sol", "effort_levels":["low","medium","high","xhigh","max"]},
            {"id":"custom", "effort_levels":["low","high"]}
        ]))
        .unwrap();
        assert!(available_efforts(&models, "gpt-6.1-sol").contains(&"max".into()));
        assert_eq!(available_efforts(&models, "custom"), ["low", "high"]);
        assert!(!available_efforts(&[], "gpt-6.1-sol").contains(&"max".into()));
    }

    #[test]
    fn missing_metadata_uses_wire_model_for_qualified_saved_routes() {
        for id in [
            "openai/gpt-6.1-sol",
            "openai-codex/gpt-6-astra",
            "claude-code/claude-fable-5-1",
            "anthropic/claude-opus-5-5",
        ] {
            let levels = available_efforts(&[], id);
            assert!(!levels.contains(&"off".into()), "{id}");
            assert!(!levels.contains(&"minimal".into()), "{id}");
            assert!(
                !levels.contains(&"max".into()),
                "legacy metadata cannot establish max support"
            );
            assert!(levels.contains(&"high".into()));
        }
        assert!(available_efforts(&[], "openai-codex/gpt-6-luna").contains(&"off".into()));
    }

    #[test]
    fn explicit_empty_effort_capability_does_not_restore_legacy_options() {
        let models: Vec<ModelInfo> = serde_json::from_value(serde_json::json!([
            {"id":"openai/gpt-6.1-sol", "effort_levels":[]},
            {"id":"openai-codex/gpt-6.1-sol"}
        ]))
        .unwrap();
        assert!(available_efforts(&models, "openai/gpt-6.1-sol").is_empty());
        assert_eq!(
            available_efforts(&models, "openai-codex/gpt-6.1-sol"),
            ["low", "medium", "high", "xhigh"]
        );
    }

    #[test]
    fn auth_choices_preserve_legacy_alias_and_api_identity() {
        let models: Vec<ModelInfo> = serde_json::from_value(serde_json::json!([
            {"id":"openai-codex/gpt-6.1-sol", "aliases":["gpt-6.1-sol"], "label":"GPT-6.1 Sol (Codex)", "effort_levels":["low","max"]},
            {"id":"openai/gpt-6.1-sol", "label":"GPT-6.1 Sol (API)", "effort_levels":["low","max"]}
        ])).unwrap();
        assert_eq!(
            choice_id(&models, "gpt-6.1-sol"),
            "openai-codex/gpt-6.1-sol"
        );
        assert_eq!(model_label(&models, "gpt-6.1-sol"), "GPT-6.1 Sol (Codex)");
        assert_eq!(
            model_label(&models, "openai/gpt-6.1-sol"),
            "GPT-6.1 Sol (API)"
        );
        assert_eq!(
            available_efforts(&models, "openai/gpt-6.1-sol"),
            ["low", "max"]
        );
        assert_eq!(choice_id(&models, ""), "");
        assert_eq!(choice_id(&models, "custom-pinned"), "custom-pinned");
    }

    #[test]
    fn unknown_pinned_model_keeps_its_identity() {
        assert_eq!(
            model_label(&[], "custom-pinned-model"),
            "custom-pinned-model"
        );
        assert_eq!(model_label(&[], ""), "Default model");
    }

    fn one_route_catalog(ready: Option<bool>, label: &str) -> Vec<ModelInfo> {
        serde_json::from_value(serde_json::json!([
            {"id":"openai-codex/gpt-6.1-sol", "provider":"openai-codex", "label":label, "ready":ready}
        ]))
        .unwrap()
    }

    #[test]
    fn a_local_model_that_takes_images_says_so_in_the_list() {
        for (local, ready, expected) in [
            (
                serde_json::json!({"loaded":true,"vision":true}),
                true,
                "V · vision",
            ),
            (
                serde_json::json!({"loaded":true,"vision":true}),
                false,
                "V · vision · connect ollama",
            ),
            (serde_json::json!({"loaded":true,"vision":false}), true, "V"),
            (serde_json::json!({"loaded":true}), true, "V"),
            (serde_json::Value::Null, true, "V"),
        ] {
            let models: Vec<ModelInfo> = serde_json::from_value(serde_json::json!([
                {"id":"ollama/v", "provider":"ollama", "label":"V", "ready":ready, "local":local}
            ]))
            .unwrap();
            assert_eq!(option_text(&models, "ollama/v", &models[0]), expected);
        }
    }

    #[test]
    fn same_id_refresh_updates_option_readiness_and_label() {
        let id = "openai-codex/gpt-6.1-sol";
        // Mount-time capture: a disconnected route renders disabled with the
        // connect hint. Regression for #144: the old row froze these at first
        // paint because the keyed <For> never re-ran its children closure.
        let mounted = one_route_catalog(Some(false), "GPT-6.1 Sol");
        let mount = &mounted[0];
        assert!(option_unavailable(&mounted, id, mount));
        assert_eq!(
            option_text(&mounted, id, mount),
            "GPT-6.1 Sol · connect openai-codex"
        );
        // fetch_models replaces the whole catalog; a same-id ready flip must be
        // observed by the row, not the mount-time snapshot.
        let connected = one_route_catalog(Some(true), "GPT-6.1 Sol");
        assert!(!option_unavailable(&connected, id, mount));
        assert_eq!(option_text(&connected, id, mount), "GPT-6.1 Sol");
        // And the reverse: a same-id ready->false refresh re-disables the row.
        let disconnected_again = one_route_catalog(Some(false), "GPT-6.1 Sol");
        assert!(option_unavailable(&disconnected_again, id, mount));
        assert_eq!(
            option_text(&disconnected_again, id, mount),
            "GPT-6.1 Sol · connect openai-codex"
        );
        // A refreshed label is observed too.
        let relabeled = one_route_catalog(Some(true), "GPT-6.1 Sol (Codex)");
        assert_eq!(option_text(&relabeled, id, mount), "GPT-6.1 Sol (Codex)");
        // Older daemons omit readiness: the row stays enabled.
        let legacy = one_route_catalog(None, "GPT-6.1 Sol");
        assert!(!option_unavailable(&legacy, id, mount));
        assert_eq!(option_text(&legacy, id, mount), "GPT-6.1 Sol");
        // Identity: while the refreshed catalog no longer lists the id (the
        // keyed row is diffing out), the mount snapshot keeps its own value
        // instead of rewriting the option to a different model.
        assert!(option_unavailable(&[], id, mount));
        assert_eq!(
            option_text(&[], id, mount),
            "GPT-6.1 Sol · connect openai-codex"
        );
    }

    #[test]
    fn models_signal_refresh_flips_rendered_option_state() {
        // The <For> row closures read the live `models` signal, so a whole-vec
        // replacement (the exact write fetch_models performs) flips same-id
        // option state without a key change.
        let owner = Owner::new();
        owner.set();
        let models = RwSignal::new(one_route_catalog(Some(false), "GPT-6.1 Sol"));
        let id = "openai-codex/gpt-6.1-sol".to_string();
        let mount = models.get_untracked()[0].clone();
        let mount_text = mount.clone();
        let text_id = id.clone();
        let unavailable = move || option_unavailable(&models.get(), &id, &mount);
        let text = move || option_text(&models.get(), &text_id, &mount_text);
        assert!(unavailable());
        assert_eq!(text(), "GPT-6.1 Sol · connect openai-codex");
        models.set(one_route_catalog(Some(true), "GPT-6.1 Sol"));
        assert!(!unavailable());
        assert_eq!(text(), "GPT-6.1 Sol");
    }
}
