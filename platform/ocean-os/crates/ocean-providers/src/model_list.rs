//! What a provider's own model list says about a model.

use serde_json::Value;

use crate::{LongPrompt, Price, ThinkingLevel, ThinkingLevels};

/// The facts that one entry of a provider's model list states. Providers have
/// different words for them, and most leave some out.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ListedModel {
    pub context_window: Option<u32>,
    /// The longest reply that the model can give.
    pub longest_reply: Option<u32>,
    pub images: Option<bool>,
    pub thinking: Option<ThinkingLevels>,
    pub price: Option<Price>,
}

impl ListedModel {
    /// Read one entry of an OpenAI-style `/models` list or of the Codex CLI's
    /// catalog, or one model of the Claude or the Gemini API.
    pub fn read(entry: &Value) -> Self {
        let count = |places: &[&str]| {
            places
                .iter()
                .find_map(|place| token_count(entry.pointer(place)?))
        };
        let images = [
            "/architecture/input_modalities",
            "/input_modalities",
            "/modalities/input",
        ]
        .iter()
        .find_map(|place| entry.pointer(place)?.as_array())
        .map(|inputs| inputs.iter().any(|input| input == "image"))
        .or_else(|| {
            [
                "/supports_image_in",
                "/capabilities/image_input/supported",
                "/capabilities/vision",
            ]
            .iter()
            .find_map(|place| entry.pointer(place)?.as_bool())
        });
        Self {
            context_window: count(&[
                "/context_window",
                "/context_length",
                // vLLM: the longest sequence it serves.
                "/max_model_len",
                "/num_ctx",
                "/max_context_length",
                "/max_input_tokens",
                "/inputTokenLimit",
            ]),
            longest_reply: count(&[
                "/max_output_tokens",
                "/max_completion_tokens",
                "/top_provider/max_completion_tokens",
                "/max_tokens",
                "/outputTokenLimit",
            ]),
            images,
            thinking: thinking(entry),
            price: price(&entry["pricing"]),
        }
    }
}

/// A number of tokens in a model list or in a server's settings.
pub fn token_count(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok().filter(|n| *n > 0)
}

/// The levels that an entry says its model has, with `Off` when it can stop
/// thinking.
fn thinking(entry: &Value) -> Option<ThinkingLevels> {
    let flag = |place: &str| entry.pointer(place).and_then(Value::as_bool);
    let with_off = |levels: ThinkingLevels, can_stop: bool| {
        if can_stop {
            levels.with(ThinkingLevel::Off)
        } else {
            levels
        }
    };
    // Kimi and Gemini say no more than whether the model thinks at all.
    if flag("/supports_reasoning") == Some(false) || flag("/thinking") == Some(false) {
        return Some(ThinkingLevels::default());
    }
    // Claude. A model without adaptive thinking takes neither an effort nor the
    // switch the way Ocean sends them.
    if let Some(adaptive) = flag("/capabilities/thinking/types/adaptive/supported") {
        if !adaptive {
            return Some(ThinkingLevels::default());
        }
        let levels = ThinkingLevel::ALL.into_iter().filter(|level| {
            flag(&format!(
                "/capabilities/effort/{}/supported",
                level.as_str()
            )) == Some(true)
        });
        let can_stop = flag("/capabilities/thinking/types/disabled/supported") == Some(true);
        return Some(with_off(levels.collect(), can_stop));
    }
    // OpenRouter. `null` stands for every effort, and without the field the
    // model takes none.
    if let Some(mandatory) = flag("/reasoning/mandatory") {
        let levels = match entry.pointer("/reasoning/supported_efforts") {
            Some(Value::Null) => ThinkingLevels::new(&ThinkingLevel::ALL[1..]),
            Some(efforts) => named_levels(efforts).unwrap_or_default(),
            None => ThinkingLevels::default(),
        };
        return Some(with_off(levels, !mandatory));
    }
    // Vercel's AI Gateway.
    if let Some(controls) = entry["reasoning_options"].as_array() {
        let levels = controls
            .iter()
            .find_map(|control| named_levels(&control["values"]))
            .unwrap_or_default();
        return Some(with_off(
            levels,
            controls.iter().any(|control| control["type"] == "toggle"),
        ));
    }
    // DeepSeek leaves `none` out of its list, and every model takes it.
    named_levels(&entry["effort"]["supported_levels"])
        .map(|levels| levels.with(ThinkingLevel::Off))
        // The Codex CLI's catalog.
        .or_else(|| named_levels(&entry["supported_reasoning_levels"]))
}

/// The levels in a list of names or of objects with an `effort`. `None` when it
/// holds none that Ocean knows.
fn named_levels(list: &Value) -> Option<ThinkingLevels> {
    let levels: ThinkingLevels = list
        .as_array()?
        .iter()
        .filter_map(|level| level["effort"].as_str().or(level.as_str()))
        .filter_map(|name| match name {
            "none" => Some(ThinkingLevel::Off),
            name => ThinkingLevel::from_name(name),
        })
        .collect();
    (!levels.is_empty()).then_some(levels)
}

/// The prices that OpenRouter and Vercel's AI Gateway list, as decimal strings in
/// dollars per token. OpenRouter gives `-1` for a router, which has no price of
/// its own.
fn price(pricing: &Value) -> Option<Price> {
    let per_million = |per_token: &Value| {
        let dollars: f64 = per_token.as_str()?.parse().ok()?;
        // Rounded, because a decimal fraction times a million is seldom exact.
        (dollars >= 0.0).then(|| (dollars * 1e12).round() / 1e6)
    };
    let either = |a: &str, b: &str| per_million(&pricing[a]).or_else(|| per_million(&pricing[b]));
    let input = either("prompt", "input")?;
    let output = either("completion", "output")?;
    let factor = |long: &Value, short: f64| {
        per_million(long)
            .filter(|_| short > 0.0)
            .map_or(1.0, |long| long / short)
    };
    let long_prompt = pricing["overrides"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|rate| {
            Some(LongPrompt {
                above: token_count(&rate["min_prompt_tokens"])?,
                input_factor: factor(&rate["prompt"], input),
                output_factor: factor(&rate["completion"], output),
            })
        })
        .or_else(|| {
            let (inputs, outputs) = (&pricing["input_tiers"][1], &pricing["output_tiers"][1]);
            Some(LongPrompt {
                // Vercel gives the first prompt length of a tier.
                above: token_count(&inputs["min"])? - 1,
                input_factor: factor(&inputs["cost"], input),
                output_factor: factor(&outputs["cost"], output),
            })
        });
    Some(Price {
        input,
        cached_input: per_million(&pricing["input_cache_read"]).unwrap_or(input),
        cache_write: per_million(&pricing["input_cache_write"]).unwrap_or(input),
        output,
        long_prompt,
        changes: None,
        source: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use ThinkingLevel::*;

    fn levels(levels: &[ThinkingLevel]) -> Option<ThinkingLevels> {
        Some(ThinkingLevels::new(levels))
    }

    /// The entries have the shape of each provider's documentation, cut down to
    /// what matters here.
    #[test]
    fn each_providers_own_words_are_understood() {
        for (provider, entry, listed) in [
            (
                "deepseek",
                json!({"id": "deepseek-next", "context_window": 1_000_000,
                    "max_output_tokens": 393_216, "input_modalities": ["text", "image"],
                    "effort": {"supported_levels": ["low", "high", "max"], "default_level": "high"}}),
                ListedModel {
                    context_window: Some(1_000_000),
                    longest_reply: Some(393_216),
                    images: Some(true),
                    thinking: levels(&[Off, Low, High, Max]),
                    price: None,
                },
            ),
            (
                "kimi",
                json!({"id": "kimi-next", "context_length": 262_144,
                    "supports_image_in": false, "supports_reasoning": false}),
                ListedModel {
                    context_window: Some(262_144),
                    images: Some(false),
                    thinking: levels(&[]),
                    ..Default::default()
                },
            ),
            (
                "anthropic",
                json!({"id": "claude-next", "max_input_tokens": 200_000, "max_tokens": null,
                    "capabilities": {
                        "image_input": {"supported": true},
                        "effort": {"supported": true, "low": {"supported": true},
                            "medium": {"supported": true}, "high": {"supported": true},
                            "xhigh": null, "max": {"supported": false}},
                        "thinking": {"supported": true, "types": {
                            "adaptive": {"supported": true}, "disabled": {"supported": true}}}}}),
                ListedModel {
                    context_window: Some(200_000),
                    images: Some(true),
                    thinking: levels(&[Off, Low, Medium, High]),
                    ..Default::default()
                },
            ),
            (
                "google",
                json!({"name": "models/gemini-next", "inputTokenLimit": 1_048_576,
                    "outputTokenLimit": 8_192, "thinking": true}),
                ListedModel {
                    context_window: Some(1_048_576),
                    longest_reply: Some(8_192),
                    ..Default::default()
                },
            ),
            (
                "openrouter",
                json!({"id": "vendor/model", "context_length": 200_000,
                    "architecture": {"input_modalities": ["text"]},
                    "top_provider": {"context_length": 200_000, "max_completion_tokens": 64_000},
                    "pricing": {"prompt": "0.0000006", "completion": "0.0000022",
                        "input_cache_read": "0.00000011", "overrides": [
                            {"utc_start": "0100", "utc_end": "0400", "prompt": "0.000001"},
                            {"min_prompt_tokens": 128_000, "prompt": "0.0000012"}]},
                    "reasoning": {"mandatory": false, "supported_efforts": ["high", "low"]}}),
                ListedModel {
                    context_window: Some(200_000),
                    longest_reply: Some(64_000),
                    images: Some(false),
                    thinking: levels(&[Off, Low, High]),
                    price: Some(Price {
                        input: 0.6,
                        cached_input: 0.11,
                        cache_write: 0.6,
                        output: 2.2,
                        long_prompt: Some(LongPrompt {
                            above: 128_000,
                            input_factor: 2.0,
                            output_factor: 1.0,
                        }),
                        changes: None,
                        source: None,
                    }),
                },
            ),
            (
                "vercel",
                json!({"id": "vendor/model", "context_window": 1_050_000, "max_tokens": 128_000,
                    "modalities": {"input": ["text", "image", "pdf"], "output": ["text"]},
                    "pricing": {"input": "0.000002", "output": "0.00001",
                        "input_cache_read": "0.0000002", "input_cache_write": "0.0000025",
                        "input_tiers": [{"cost": "0.000002", "min": 0, "max": 272_001},
                            {"cost": "0.000004", "min": 272_001}],
                        "output_tiers": [{"cost": "0.00001", "min": 0, "max": 272_001},
                            {"cost": "0.000015", "min": 272_001}]},
                    "reasoning_options": [{"type": "toggle"},
                        {"type": "effort", "values": ["low", "medium", "high"]}]}),
                ListedModel {
                    context_window: Some(1_050_000),
                    longest_reply: Some(128_000),
                    images: Some(true),
                    thinking: levels(&[Off, Low, Medium, High]),
                    price: Some(Price {
                        input: 2.0,
                        cached_input: 0.2,
                        cache_write: 2.5,
                        output: 10.0,
                        long_prompt: Some(LongPrompt {
                            above: 272_000,
                            input_factor: 2.0,
                            output_factor: 1.5,
                        }),
                        changes: None,
                        source: None,
                    }),
                },
            ),
            (
                "groq",
                json!({"id": "llama", "context_window": 131_072, "max_completion_tokens": 32_768}),
                ListedModel {
                    context_window: Some(131_072),
                    longest_reply: Some(32_768),
                    ..Default::default()
                },
            ),
            (
                "mistral",
                json!({"id": "mistral", "max_context_length": 256_000,
                    "capabilities": {"completion_chat": true, "vision": true}}),
                ListedModel {
                    context_window: Some(256_000),
                    images: Some(true),
                    ..Default::default()
                },
            ),
            (
                "codex",
                json!({"slug": "gpt-next", "context_window": 300_000,
                    "supported_reasoning_levels": [{"effort": "medium"}, {"effort": "ultra"}]}),
                ListedModel {
                    context_window: Some(300_000),
                    thinking: levels(&[Medium]),
                    ..Default::default()
                },
            ),
            // A list that names models and nothing else.
            (
                "openai",
                json!({"id": "gpt-next", "object": "model", "owned_by": "openai"}),
                ListedModel::default(),
            ),
        ] {
            assert_eq!(ListedModel::read(&entry), listed, "{provider}");
        }
    }

    #[test]
    fn a_window_has_one_order_of_precedence() {
        let mut entry = json!({"context_window": 4, "context_length": 3, "max_model_len": 2,
            "num_ctx": 1});
        for (name, window) in [
            ("context_window", 4),
            ("context_length", 3),
            ("max_model_len", 2),
            ("num_ctx", 1),
        ] {
            assert_eq!(ListedModel::read(&entry).context_window, Some(window));
            // A zero is as good as nothing.
            entry[name] = json!(0);
        }
        assert_eq!(ListedModel::read(&entry).context_window, None);
    }

    #[test]
    fn openrouter_tells_every_effort_from_none() {
        for (reasoning, thinking) in [
            (
                json!({"mandatory": false, "supported_efforts": null}),
                &ThinkingLevel::ALL[..],
            ),
            (
                json!({"mandatory": true, "supported_efforts": null}),
                &ThinkingLevel::ALL[1..],
            ),
            (json!({"mandatory": true}), &[]),
            (json!({"mandatory": false}), &[Off]),
        ] {
            let listed = ListedModel::read(&json!({"reasoning": reasoning.clone()}));
            assert_eq!(listed.thinking, levels(thinking), "{reasoning}");
        }
    }

    #[test]
    fn a_claude_model_that_is_not_adaptive_has_no_level() {
        let entry = json!({"capabilities": {
            "effort": {"supported": true, "low": {"supported": true}},
            "thinking": {"types": {"adaptive": {"supported": false},
                "enabled": {"supported": true}, "disabled": {"supported": true}}}}});
        assert_eq!(ListedModel::read(&entry).thinking, levels(&[]));
    }

    #[test]
    fn a_router_has_no_price_of_its_own() {
        let entry = json!({"pricing": {"prompt": "-1", "completion": "-1"}});
        assert_eq!(ListedModel::read(&entry).price, None);
    }
}
