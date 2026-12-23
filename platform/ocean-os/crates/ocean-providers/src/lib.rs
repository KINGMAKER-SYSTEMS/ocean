//! Ocean-owned provider registry, model mapping, auth resolution, and readiness.
//!
//! This crate is intentionally independent from Pi runtime/auth types. It owns the
//! provider/auth decision for Ocean callers; temporary adapters can translate the
//! resolved config into legacy runtime structs at the edge.

mod auth_file;
mod login_hub;
mod native_claude;
mod native_cli;
mod operator_key;
pub use login_hub::{
    parse_login_hub_url, valid_login_hub_key, HubRoute, LOGIN_HUB_KEY_ENV, LOGIN_HUB_URL_ENV,
};
mod refusals;

#[cfg(unix)]
pub use operator_key::validate_operator_key_file;
pub use operator_key::{read_operator_key, OPERATOR_KEY_FILE};

pub use auth_file::{lock_auth_file, AuthFileGuard, AuthFileWriteError, AUTH_FILE_LOCK_WAIT};
pub use native_claude::{native_claude_refresh, NativeClaudeRefresh};
pub use native_cli::{
    antigravity_models, native_cli_executable, native_cli_status, NativeCliStatus,
};

pub use refusals::{
    account_key, RefusalAccount, RefusalObservation, RefusalProjection, RefusalStore,
    UnreadyDetails, UnreadyReason, MAX_REFUSAL_TTL,
};

use std::{
    collections::BTreeMap,
    fmt,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

const DEEPSEEK_BASE_URL: &str = "https://api.deepseek.com/v1";
const XAI_BASE_URL: &str = "https://api.x.ai/v1";
/// xAI's chat models. They are selected as `xai/<id>` only, because the bare
/// ids belong to the Grok CLI.
const XAI_MODELS: [(&str, &str); 4] = [
    ("grok-4.7", "Grok 4.7"),
    ("grok-4.6", "Grok 4.6"),
    ("grok-4.5", "Grok 4.5"),
    ("grok-4.3", "Grok 4.3"),
];
const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
const CODEX_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";
const ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
// MiniMax's international platform. A key works on one platform only: the
// mainland one (api.minimaxi.com) answers an international key with 401.
// Override with `OCEAN_MINIMAX_BASE_URL`.
const MINIMAX_BASE_URL: &str = "https://api.minimax.io/v1";
const MOONSHOT_BASE_URL: &str = "https://api.moonshot.ai/v1";
// Kimi CODING SUBSCRIPTION endpoint (the "kimi code" plan). Unlike the raw
// metered Moonshot API above, this speaks the Anthropic Messages wire protocol
// (verified live: POST {base}/v1/messages, x-api-key auth, returns signed
// thinking) and bills against the subscription, not per-token balance. This is
// what fixes the "insufficient balance" 429 for plan users (TASK-19).
// Kimi gives this address for China and https://api.kimi.ai/coding for the rest
// of the world. Override with `OCEAN_KIMI_CODING_BASE_URL`.
const KIMI_CODING_BASE_URL: &str = "https://api.kimi.com/coding";
// Google Generative AI (Gemini). Routed through ocean-protocol's
// `google-generative-ai` provider, which targets the v1beta surface under
// this base — not an OpenAI-compatible endpoint.
const GOOGLE_BASE_URL: &str = "https://generativelanguage.googleapis.com";
// Z.AI / Zhipu GLM coding plan (OpenAI-compatible chat-completions; GLM-4/5
// family). The default targets the Z.AI coding plan; override the base with
// `OCEAN_GLM_BASE_URL` to reach the Zhipu coding plan or the bigmodel open
// platform instead.
const GLM_BASE_URL: &str = "https://api.z.ai/api/coding/paas/v4";

/// Stable provider identifier used by Ocean runtime components.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderId {
    DeepSeek,
    OpenAi,
    /// OpenAI Codex over a ChatGPT subscription OAuth token (Responses API).
    OpenAiCodex,
    /// ChatGPT-plan OAuth over the public OpenAI Responses API.
    OpenAiChatGpt,
    Anthropic,
    /// Claude Code over Anthropic Messages wire protocol, authenticated with a
    /// Claude Code OAuth bearer token (not an x-api-key).
    ClaudeCode,
    /// MiniMax (OpenAI-compatible chat-completions; M2 family).
    MiniMax,
    /// Moonshot AI / Kimi (OpenAI-compatible chat-completions; K2/K3 family).
    Kimi,
    /// Kimi CODING SUBSCRIPTION ("kimi code" plan): Anthropic-messages wire at
    /// api.kimi.com/coding, billed against the plan, not metered balance.
    KimiCoding,
    /// Z.AI / Zhipu GLM (OpenAI-compatible chat-completions; GLM-4/5 family).
    Glm,
    /// Google Generative AI (Gemini family; v1beta generativelanguage API).
    Google,
    /// xAI Grok via Chat Completions.
    Xai,
    /// Grok subscription CLI; authentication remains CLI-owned.
    Grok,
    /// Cursor subscription CLI; authentication remains CLI-owned.
    Cursor,
    /// Antigravity subscription CLI; authentication remains CLI-owned.
    Antigravity,
    OpenAiCompatible,
    Ollama,
    LlamaCpp,
    /// A model server on another machine, named in `OCEAN_MESH_PEERS` and
    /// selected as `mesh/<model>@<peer>`. OpenAI-compatible and keyless, like
    /// the local providers; the agent loop and its tools stay on this machine.
    Mesh,
    Fake,
}

impl ProviderId {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DeepSeek => "deepseek",
            Self::OpenAi => "openai",
            Self::OpenAiCodex => "openai-codex",
            Self::OpenAiChatGpt => "openai-chatgpt",
            Self::Anthropic => "anthropic",
            Self::ClaudeCode => "claude-code",
            Self::MiniMax => "minimax",
            Self::Kimi => "kimi",
            Self::KimiCoding => "kimi-coding",
            Self::Glm => "glm",
            Self::Google => "google",
            Self::Xai => "xai",
            Self::Grok => "grok",
            Self::Cursor => "cursor",
            Self::Antigravity => "antigravity",
            Self::OpenAiCompatible => "openai-compatible",
            Self::Ollama => "ollama",
            Self::LlamaCpp => "llama-cpp",
            Self::Mesh => "mesh",
            Self::Fake => "fake",
        }
    }

    pub fn credential_env_names(&self) -> &'static [&'static str] {
        match self {
            Self::DeepSeek => &["OCEAN_DEEPSEEK_API_KEY", "DEEPSEEK_API_KEY"],
            Self::OpenAi | Self::OpenAiCompatible => &["OCEAN_OPENAI_API_KEY", "OPENAI_API_KEY"],
            // Codex uses the OAuth token from auth.json / Codex CLI auth, not
            // an env API key.
            Self::OpenAiCodex => &[],
            Self::OpenAiChatGpt => &[],
            // Claude Code env credentials are OAuth bearer access tokens.
            Self::ClaudeCode => &["OCEAN_CLAUDE_CODE_ACCESS_TOKEN", "CLAUDE_CODE_ACCESS_TOKEN"],
            Self::Anthropic => &["OCEAN_ANTHROPIC_API_KEY", "ANTHROPIC_API_KEY"],
            Self::MiniMax => &["OCEAN_MINIMAX_API_KEY", "MINIMAX_API_KEY"],
            Self::Kimi => &["OCEAN_MOONSHOT_API_KEY", "MOONSHOT_API_KEY", "KIMI_API_KEY"],
            Self::KimiCoding => &["OCEAN_KIMI_CODING_KEY", "KIMI_CODING_API_KEY"],
            Self::Glm => &[
                "OCEAN_GLM_API_KEY",
                "GLM_API_KEY",
                "ZAI_API_KEY",
                "ZHIPUAI_API_KEY",
                "BIGMODEL_API_KEY",
            ],
            Self::Xai => &["XAI_API_KEY"],
            // `GEMINI_API_KEY` is Google's own canonical env var (their SDKs
            // default to it). The GoogleProvider in ocean-protocol reads both
            // GOOGLE_API_KEY and GEMINI_API_KEY, so the registry's readiness
            // check must accept the same set — otherwise an operator who set
            // only GEMINI_API_KEY fails preflight ("missing credential") and
            // Gemini is silently unroutable even though the provider could auth.
            Self::Grok | Self::Cursor | Self::Antigravity => &[],
            Self::Google => &["OCEAN_GOOGLE_API_KEY", "GOOGLE_API_KEY", "GEMINI_API_KEY"],
            Self::Ollama | Self::LlamaCpp | Self::Mesh | Self::Fake => &[],
        }
    }

    pub fn requires_credential(&self) -> bool {
        !matches!(
            self,
            Self::Ollama
                | Self::LlamaCpp
                | Self::Mesh
                | Self::Grok
                | Self::Cursor
                | Self::Antigravity
                | Self::Fake
        )
    }
}

const LOCAL_PROVIDERS: [(ProviderId, &str, &str, &str); 2] = [
    (
        ProviderId::Ollama,
        "OCEAN_OLLAMA_MODELS",
        "OCEAN_OLLAMA_BASE_URL",
        "http://127.0.0.1:11434/v1",
    ),
    (
        ProviderId::LlamaCpp,
        "OCEAN_LLAMA_CPP_MODELS",
        "OCEAN_LLAMA_CPP_BASE_URL",
        "http://127.0.0.1:8080/v1",
    ),
];

fn local_model_name(name: &str) -> bool {
    !name.is_empty()
        && !name
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
}

/// The provider and model of a selection on a local engine or the configured
/// OpenAI-compatible endpoint. Their own ids may hold `/` and `@`.
fn qualified_local_model(spec: &str) -> Option<(&str, &str)> {
    let (provider, name) = spec.split_once('/')?;
    let local = provider == OPENAI_COMPATIBLE
        || LOCAL_PROVIDERS
            .iter()
            .any(|(id, _, _, _)| id.as_str() == provider);
    local.then_some((provider, name))
}

fn local_model_routes(env: &ProviderEnv) -> Vec<ModelRoute> {
    let mut routes = Vec::new();
    for (provider, models_var, _, _) in LOCAL_PROVIDERS {
        let mut seen = std::collections::BTreeSet::new();
        for name in env
            .get(models_var)
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
        {
            if local_model_name(name) && seen.insert(name) {
                routes.push(ModelRoute {
                    id: format!("{}/{name}", provider.as_str()),
                    model_id: name.into(),
                    provider: provider.as_str().into(),
                    label: format!("{name} ({})", provider.as_str()),
                    ready: false,
                    unready: Default::default(),
                    effort_levels: Vec::new(),
                    aliases: Vec::new(),
                });
            }
        }
    }
    routes
}

/// Provider id of the operator-configured OpenAI-compatible endpoint.
const OPENAI_COMPATIBLE: &str = "openai-compatible";

/// Whether `name` can be a wire model id on a local or OpenAI-compatible
/// backend. Ids are otherwise opaque: case, tags and slashes are preserved.
pub fn is_local_model_name(name: &str) -> bool {
    local_model_name(name)
}

/// Env var naming model servers on other machines that this daemon may route
/// to: comma-separated `name=url` pairs, where `url` is the server's
/// OpenAI-compatible base (for Ollama, `http://<host>:11434/v1`). Not a secret.
pub const MESH_PEERS_ENV: &str = "OCEAN_MESH_PEERS";

/// One named model server from [`MESH_PEERS_ENV`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeshPeer {
    /// Short slug used in selections: `<model>@<name>`.
    pub name: String,
    /// OpenAI-compatible base URL, without a trailing slash.
    pub base_url: String,
}

fn mesh_peer_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
}

fn mesh_peer_url(url: &str) -> bool {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"));
    // No user info: a credential in the URL would be shown in routes and logs.
    rest.is_some_and(|rest| {
        !rest.is_empty()
            && !rest.starts_with('/')
            && !url.contains('@')
            && !url.chars().any(|c| c.is_whitespace() || c.is_control())
    })
}

/// Parse a [`MESH_PEERS_ENV`] value into its valid peers and the entries it
/// rejects. An entry is rejected when it is not `name=url`, the name is not a
/// lowercase slug, the URL is not plain `http(s)://host...` without user info,
/// or the name repeats an earlier entry.
pub fn parse_mesh_peers(raw: &str) -> (Vec<MeshPeer>, Vec<String>) {
    let mut peers: Vec<MeshPeer> = Vec::new();
    let mut rejected = Vec::new();
    for entry in raw
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
    {
        let parsed = entry.split_once('=').and_then(|(name, url)| {
            let (name, url) = (name.trim(), url.trim().trim_end_matches('/'));
            (mesh_peer_name(name)
                && mesh_peer_url(url)
                && !peers.iter().any(|peer| peer.name == name))
            .then(|| MeshPeer {
                name: name.into(),
                base_url: url.into(),
            })
        });
        match parsed {
            Some(peer) => peers.push(peer),
            None => rejected.push(entry.to_string()),
        }
    }
    (peers, rejected)
}

/// The valid peers named in [`MESH_PEERS_ENV`].
pub fn mesh_peers(env: &ProviderEnv) -> Vec<MeshPeer> {
    parse_mesh_peers(env.get(MESH_PEERS_ENV).unwrap_or_default()).0
}

/// The configured peer and wire model of `spec` when it is a mesh selection:
/// `mesh/<model>@<peer>`, or bare `<model>@<peer>`, for a configured peer.
fn mesh_selection<'a>(env: &ProviderEnv, spec: &'a str) -> Option<(MeshPeer, &'a str)> {
    let (model, peer) = spec
        .strip_prefix("mesh/")
        .unwrap_or(spec)
        .rsplit_once('@')?;
    let peer = mesh_peers(env)
        .into_iter()
        .find(|known| known.name == peer)?;
    Some((peer, model))
}

/// The model id a mesh selection sends to its peer. A mesh selection's model
/// is `<wire id>@<peer>`, so that every `<provider>/<model>` round trip
/// (persisted choice, session pin, fallback list) keeps the peer.
pub fn mesh_wire_model(model: &str) -> &str {
    model.rsplit_once('@').map_or(model, |(wire, _)| wire)
}

/// The selection model and picker label of a discovered `name`: the wire id
/// itself on a local endpoint, `<name>@<peer>` on a mesh peer.
fn discovered_names(
    env: &ProviderEnv,
    source: &DiscoveredLocalModels,
    name: &str,
    label_tag: &str,
) -> Option<(String, String)> {
    let count = |window: u32| {
        if window.is_multiple_of(1_048_576) {
            format!("{}M", window / 1_048_576)
        } else if window.is_multiple_of(1024) {
            format!("{}K", window / 1024)
        } else {
            window.to_string()
        }
    };
    // The selected alias may not be the tag the backend reported on: a
    // sibling of the same weights describes the same serving context.
    let context_window = source
        .local
        .get(name)
        .and_then(|state| state.context_window)
        .or_else(|| {
            let digest = source.ollama_tags.get(name)?;
            source
                .local
                .iter()
                .filter(|(tag, state)| {
                    state.context_window.is_some()
                        && source.ollama_tags.get(tag.as_str()) == Some(digest)
                })
                .max_by_key(|(_, state)| (state.loaded == Some(true), state.context_window))
                .and_then(|(_, state)| state.context_window)
        });
    let served_quant = source
        .served_quants
        .get(name)
        .map(String::as_str)
        .or_else(|| {
            let digest = source.ollama_tags.get(name)?;
            source
                .served_quants
                .iter()
                .find(|(tag, _)| source.ollama_tags.get(tag.as_str()) == Some(digest))
                .map(|(_, quant)| quant.as_str())
        });
    let with_context = |mut label: String| {
        if let Some(window) = context_window {
            label.push_str(&format!(" · {} ctx", count(window)));
        }
        label
    };
    if source.provider != ProviderId::Mesh.as_str() {
        let label = match served_quant {
            Some(quant) => local_model_label_with_quant(
                &replace_tag_quant(label_tag, quant),
                "Local",
                Some(quant),
            ),
            None if source.provider == ProviderId::Ollama.as_str()
                || source.ollama_tags.contains_key(name) =>
            {
                local_model_label(label_tag, "Local")
            }
            None => format!("{name} ({})", source.provider),
        };
        return Some((name.to_string(), with_context(label)));
    }
    let peer = mesh_peers(env)
        .into_iter()
        .find(|peer| same_base_url(&peer.base_url, &source.base_url))?;
    let label = match served_quant {
        Some(quant) => local_model_label_with_quant(
            &replace_tag_quant(label_tag, quant),
            &peer.name,
            Some(quant),
        ),
        None => local_model_label(label_tag, &peer.name),
    };
    Some((format!("{name}@{}", peer.name), with_context(label)))
}

fn hugging_face_repo(tag: &str) -> Option<&str> {
    let (_, repo_tag) = tag.strip_prefix("hf.co/")?.split_once('/')?;
    let (repo, _) = repo_tag.rsplit_once(':')?;
    (!repo.is_empty() && !repo.contains('/')).then_some(repo)
}

fn looks_like_quant(variant: &str) -> bool {
    let compact = variant.to_ascii_lowercase().replace(['-', '_'], "");
    let compact = compact.strip_suffix("mtp").unwrap_or(&compact);
    let quant = compact.strip_prefix('o').unwrap_or(compact);
    let digits_then = |prefix: &str, suffixes: &[&str]| {
        quant.strip_prefix(prefix).is_some_and(|rest| {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            digits > 0 && suffixes.contains(&&rest[digits..])
        })
    };

    matches!(quant, "fp16" | "fp8" | "bf16" | "f16" | "f8")
        || digits_then("q", &["", "k", "ks", "km", "kl", "e", "s", "m", "l"])
        || digits_then("iq", &["", "xs", "xxs", "nl", "s", "m", "l"])
        || digits_then("nvfp", &[""])
        || digits_then("mxfp", &[""])
}

fn quant_parts(parts: &[&str]) -> usize {
    let Some(first) = parts.first() else {
        return 0;
    };
    if !looks_like_quant(first) {
        return 0;
    }

    let lower = first.to_ascii_lowercase().replace('_', "");
    let quant = lower.strip_prefix('o').unwrap_or(&lower);
    let stem_digits = |prefix: &str| {
        quant
            .strip_prefix(prefix)
            .filter(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
            .is_some()
    };

    if stem_digits("q") {
        if parts
            .get(1)
            .is_some_and(|part| part.eq_ignore_ascii_case("k"))
        {
            return 2 + usize::from(parts.get(2).is_some_and(|part| {
                matches!(part.to_ascii_lowercase().as_str(), "s" | "m" | "l")
            }));
        }
        let digit_suffixes = parts[1..]
            .iter()
            .take_while(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
            .count();
        if digit_suffixes > 0 {
            return 1 + digit_suffixes;
        }
    }
    if stem_digits("iq")
        && parts
            .get(1)
            .is_some_and(|part| matches!(part.to_ascii_lowercase().as_str(), "xs" | "xxs" | "nl"))
    {
        return 2;
    }
    1 + usize::from(
        parts
            .get(1)
            .is_some_and(|part| part.eq_ignore_ascii_case("mtp")),
    )
}

fn replace_tag_quant(tag: &str, quant: &str) -> String {
    let Some((name, variant)) = tag.rsplit_once(':') else {
        return format!("{tag}:{quant}");
    };
    if hugging_face_repo(tag).is_some() {
        return format!("{name}:{quant}");
    }

    let parts = variant.split('-').collect::<Vec<_>>();
    for start in 0..parts.len() {
        let count = quant_parts(&parts[start..]);
        if count > 0 {
            let mut rewritten = Vec::with_capacity(parts.len() - count + 1);
            rewritten.extend_from_slice(&parts[..start]);
            rewritten.push(quant);
            rewritten.extend_from_slice(&parts[start + count..]);
            return format!("{name}:{}", rewritten.join("-"));
        }
    }
    format!("{tag}-{quant}")
}

fn local_model_label(tag: &str, location: &str) -> String {
    local_model_label_with_quant(tag, location, None)
}

fn local_model_label_with_quant(tag: &str, location: &str, quantization: Option<&str>) -> String {
    let (name, variant) = tag
        .rsplit_once(':')
        .filter(|(_, variant)| !variant.contains('/'))
        .unwrap_or((tag, ""));
    let title = |word: &str| {
        let mut letters = word.chars();
        letters.next().map_or_else(String::new, |first| {
            format!("{}{}", first.to_uppercase(), letters.as_str())
        })
    };
    let (name, variant) = if let Some(repo) = hugging_face_repo(tag) {
        let name = repo
            .strip_suffix("-GGUF")
            .or_else(|| repo.strip_suffix("_GGUF"))
            .unwrap_or(repo)
            .replace(['-', '_'], " ");
        let variant = match variant.to_ascii_lowercase().as_str() {
            "oq4e" | "oq4e-mtp" | "oq4e_mtp" => "oQ4e".into(),
            _ => variant.to_owned(),
        };
        (name, variant)
    } else {
        let mut name = name
            .split(['-', '_'])
            .map(title)
            .collect::<Vec<_>>()
            .join(" ");
        let mut parts = variant.split('-').peekable();
        while let Some(size) = parts.next_if(|part| {
            let size = part.strip_prefix('a').unwrap_or(part);
            size.strip_suffix(['b', 'm'])
                .is_some_and(|n| n.parse::<f32>().is_ok())
        }) {
            name.push(' ');
            name.push_str(&size.to_ascii_uppercase());
        }
        let variant = parts.collect::<Vec<_>>().join("-");
        let variant = match variant.to_ascii_lowercase().as_str() {
            "oq4e" | "oq4e-mtp" | "oq4e_mtp" => "oQ4e".into(),
            "q4km" | "q4-k-m" => "Q4_K_M".into(),
            "q8" => "Q8_0".into(),
            other if other.starts_with("nvfp") || other.starts_with('q') => {
                variant.to_ascii_uppercase()
            }
            _ => variant
                .split(['-', '_'])
                .map(title)
                .collect::<Vec<_>>()
                .join(" "),
        };
        (name, variant)
    };
    let variant = quantization.unwrap_or(&variant).to_owned();
    let mut letters = location.chars();
    let location = letters
        .next()
        .map(|first| format!("{}{}", first.to_uppercase(), letters.as_str()))
        .unwrap_or_default();
    if variant.is_empty() {
        format!("{name} · {location}")
    } else {
        format!("{name} · {variant} · {location}")
    }
}

fn registry_tag(tag: &str) -> bool {
    tag.split_once('/')
        .is_some_and(|(host, _)| host.contains(['.', ':']) || host == "localhost")
}

/// The model a tag names without its quantization: `qwen3:8b-q4_K_M`,
/// `qwen3-8b:q4km` and `qwen3-8b-q4_k_m` all name `qwen3-8b`. Case does not
/// distinguish models, and a revision that is not a quantization is kept.
fn tag_name(tag: &str) -> String {
    let (name, variant) = tag.rsplit_once(':').unwrap_or(("", tag));
    let parts: Vec<&str> = variant.split('-').collect();
    for start in 0..parts.len() {
        if quant_parts(&parts[start..]) == 0 {
            continue;
        }
        let model = parts[..start].join("-");
        return if name.is_empty() {
            model
        } else if model.is_empty() {
            name.to_owned()
        } else {
            format!("{name}:{model}")
        }
        .to_ascii_lowercase();
    }
    tag.to_ascii_lowercase()
}

/// One endpoint whose served models the daemon may discover for the picker.
/// `Debug` never prints the bearer secret.
#[derive(Debug, Clone)]
pub struct LocalModelSource {
    pub provider: ProviderId,
    /// OpenAI-compatible base URL (`GET {base_url}/models` lists its models).
    pub base_url: String,
    /// Bearer credential for the listing request, when the route uses one.
    pub bearer: Option<SecretString>,
}

/// Endpoints this environment is configured to route to and whose model lists
/// can be discovered: the `OCEAN_OPENAI_BASE_URL` endpoint, plus Ollama and
/// llama.cpp once the operator has named a base URL or a model list for them.
/// An unconfigured local provider is never probed at its default address.
pub fn local_model_sources(env: &ProviderEnv) -> Vec<LocalModelSource> {
    let mut sources = Vec::new();
    if let Some(base_url) = env.setting("OCEAN_OPENAI_BASE_URL") {
        sources.push(LocalModelSource {
            provider: ProviderId::OpenAiCompatible,
            base_url: base_url.to_string(),
            bearer: resolve_credential(env, &ProviderId::OpenAiCompatible)
                .ok()
                .flatten()
                .map(|credential| credential.secret),
        });
    }
    for (provider, models_var, url_var, default_url) in LOCAL_PROVIDERS {
        if env.setting(url_var).is_none() && env.setting(models_var).is_none() {
            continue;
        }
        sources.push(LocalModelSource {
            provider,
            base_url: env.setting(url_var).unwrap_or(default_url).to_string(),
            bearer: None,
        });
    }
    // Mesh peers are keyless: their trust boundary is the tailnet.
    for peer in mesh_peers(env) {
        sources.push(LocalModelSource {
            provider: ProviderId::Mesh,
            base_url: peer.base_url,
            bearer: None,
        });
    }
    sources
}

/// Serving metadata reported by a local backend.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct LocalModelState {
    /// Catalog endpoint identity: `local` on this machine or the mesh peer name.
    pub endpoint: Option<String>,
    pub loaded: Option<bool>,
    pub size_bytes: Option<u64>,
    pub context_window: Option<u32>,
    pub expires_at: Option<String>,
    /// Whether the model takes images; absent when nothing says so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vision: Option<bool>,
}

/// Models one [`LocalModelSource`] reported as served and able to call tools.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveredLocalModels {
    pub provider: String,
    pub base_url: String,
    pub models: Vec<String>,
    /// Native Ollama digests for served tags. All tags remain in `models`.
    pub ollama_tags: BTreeMap<String, String>,
    /// Quantization levels reported by the serving backend, keyed by model id.
    pub served_quants: BTreeMap<String, String>,
    pub local: BTreeMap<String, LocalModelState>,
    pub configured_contexts: BTreeMap<String, u32>,
    /// Models the endpoint lists whose capability lookup has not completed.
    /// They are not routed, and selecting one is unverified rather than
    /// refused: discovery can veto, never invent, a route.
    pub unverified: Vec<String>,
    /// Whether the endpoint's latest refresh succeeded. `models` may be an
    /// older listing when it did not. Mesh routes are ready only when it is
    /// true, so a peer that went offline shows its models as unavailable.
    pub reachable: bool,
}

impl DiscoveredLocalModels {
    /// How many entries the model picker shows for this source: tags that
    /// serve the same weights (one Ollama digest and serving context) count once.
    pub fn picker_model_count(&self) -> usize {
        self.picker_models().count()
    }

    /// Return (advertised id, label tag), in the order weights first appear.
    fn picker_models(&self) -> impl Iterator<Item = (&str, &str)> {
        let mut default_contexts = BTreeMap::new();
        for (tag, context) in &self.configured_contexts {
            if let Some(digest) = self.ollama_tags.get(tag) {
                default_contexts.entry(digest).or_insert(context);
            }
        }
        // Weights group by their /api/tags digest and serving context. A tag
        // without a digest joins the siblings that name the same model at the
        // same reported quantization: that is evidence the backend serves one
        // model under two ids. A quantization alone is a weight format, not
        // model identity, so differently named models never share an entry.
        let group = move |tag: &String| -> Option<(String, Option<u32>)> {
            if let Some(digest) = self.ollama_tags.get(tag) {
                let context = self
                    .configured_contexts
                    .get(tag)
                    .or_else(|| default_contexts.get(digest).copied());
                return Some(((*digest).to_owned(), context.copied()));
            }
            let quant = self.served_quants.get(tag)?;
            let name = tag_name(tag);
            let same = |model: &str| {
                self.served_quants.get(model) == Some(quant) && tag_name(model) == name
            };
            let digest = self
                .models
                .iter()
                .filter(|model| same(model))
                .find_map(|model| self.ollama_tags.get(model.as_str()));
            let context = self.configured_contexts.get(tag).copied().or_else(|| {
                digest.and_then(|digest| default_contexts.get(digest).map(|context| **context))
            });
            Some((
                digest.map_or_else(|| format!("{name}@{quant}"), |digest| (*digest).to_owned()),
                context,
            ))
        };
        let mut groups = BTreeMap::new();
        for tag in &self.models {
            if let Some(key) = group(tag) {
                let (id, label_tag) = groups.entry(key).or_insert((tag, tag));
                if registry_tag(id) && !registry_tag(tag) {
                    *id = tag;
                }
                if hugging_face_repo(label_tag).is_none() && hugging_face_repo(tag).is_some() {
                    *label_tag = tag;
                }
            }
        }
        // A group carrying a served quant labels from its native tag instead
        // of the Hugging Face alias: the quant rewrites onto a served id.
        for tag in &self.models {
            let Some(key) = group(tag) else { continue };
            let Some((_, label_tag)) = groups.get_mut(&key) else {
                continue;
            };
            if hugging_face_repo(label_tag).is_some()
                && hugging_face_repo(tag).is_none()
                && self.models.iter().any(|model| {
                    self.served_quants.contains_key(model.as_str())
                        && group(model).as_ref() == Some(&key)
                })
            {
                *label_tag = tag;
            }
        }
        self.models.iter().filter_map(move |tag| {
            if let Some(key) = group(tag) {
                groups
                    .remove(&key)
                    .map(|(id, label_tag)| (id.as_str(), label_tag.as_str()))
            } else {
                Some((tag.as_str(), tag.as_str()))
            }
        })
    }
}

fn same_base_url(left: &str, right: &str) -> bool {
    left.trim().trim_end_matches('/') == right.trim().trim_end_matches('/')
}

/// The selection `spec` resolves to in `env`, when that is exactly `model` on
/// `provider` at `base_url`.
fn resolves_to(env: &ProviderEnv, spec: &str, provider: &str, base_url: &str, model: &str) -> bool {
    let mut probe = env.clone();
    probe.vars.insert("OCEAN_MODEL".into(), spec.into());
    resolve_model_selection(&probe).is_ok_and(|selection| {
        selection.provider.as_str() == provider
            && selection.model == model
            && same_base_url(&selection.base_url, base_url)
    })
}

fn provider_ready(
    env: &ProviderEnv,
    spec: &str,
) -> (bool, Option<CredentialSource>, UnreadyDetails) {
    let mut probe = env.clone();
    probe.vars.insert("OCEAN_MODEL".into(), spec.into());
    match resolve_provider_config(&probe) {
        Ok(config) => {
            let status =
                native_cli::native_cli_status_with(&config.selection.provider, &probe.vars);
            let readiness = provider_readiness(&config, status);
            if config.selection.provider == ProviderId::OpenAi
                && openai_env_key_belongs_to_compatible_endpoint(
                    env,
                    readiness.credential_source.as_ref(),
                )
            {
                (false, None, UnreadyReason::NoCredential.into())
            } else {
                (readiness.ok, readiness.credential_source, readiness.unready)
            }
        }
        Err(_) => Default::default(),
    }
}

/// Picker routes for discovered models, as `<provider>/<wire id>`. A route is
/// emitted only when that id resolves back to the discovering provider and
/// base URL in `env`, so every listed route is selectable as listed.
pub fn discovered_model_routes(
    env: &ProviderEnv,
    discovered: &[DiscoveredLocalModels],
) -> Vec<ModelRoute> {
    let mut rows = configured_discovered_routes(env, discovered);
    RefusalProjection::for_env(env).apply_catalog(env, &mut [], &mut rows);
    rows
}

pub fn configured_discovered_routes(
    env: &ProviderEnv,
    discovered: &[DiscoveredLocalModels],
) -> Vec<ModelRoute> {
    let mut seen = std::collections::BTreeSet::new();
    let mut routes = Vec::new();
    for source in discovered {
        let mut ready = None;
        let mesh = source.provider == ProviderId::Mesh.as_str();
        for (name, label_tag) in source.picker_models() {
            if !local_model_name(name) {
                continue;
            }
            let Some((model_id, label)) = discovered_names(env, source, name, label_tag) else {
                continue;
            };
            let id = format!("{}/{model_id}", source.provider);
            if !resolves_to(env, &id, &source.provider, &source.base_url, &model_id)
                || !seen.insert(id.clone())
            {
                continue;
            }
            let (ready, _, unready) = ready.get_or_insert_with(|| provider_ready(env, &id));
            routes.push(ModelRoute {
                id,
                model_id,
                provider: source.provider.clone(),
                label,
                ready: *ready && (!mesh || source.reachable),
                unready: *unready,
                effort_levels: Vec::new(),
                aliases: Vec::new(),
            });
        }
    }
    routes
}

/// Legacy bare-id picker entries for discovered models. The legacy list
/// promises that selecting `id` yields `current.model == id` on the declared
/// provider, so a discovered model is listed here only when its bare wire id
/// resolves to the discovering provider and base URL in `env` (for example
/// under an ambient `OCEAN_PROVIDER`). Every discovered model is still
/// selectable through its qualified [`discovered_model_routes`] id.
pub fn discovered_ready_models(
    env: &ProviderEnv,
    discovered: &[DiscoveredLocalModels],
) -> Vec<ReadyModel> {
    let mut rows = configured_discovered_models(env, discovered);
    RefusalProjection::for_env(env).apply_catalog(env, &mut rows, &mut []);
    rows
}

pub fn configured_discovered_models(
    env: &ProviderEnv,
    discovered: &[DiscoveredLocalModels],
) -> Vec<ReadyModel> {
    let mut seen: std::collections::BTreeSet<String> =
        known_models().into_iter().map(|model| model.id).collect();
    let mut models = Vec::new();
    for source in discovered {
        let mut ready = None;
        let mesh = source.provider == ProviderId::Mesh.as_str();
        for (name, label_tag) in source.picker_models() {
            if !local_model_name(name) {
                continue;
            }
            let Some((id, label)) = discovered_names(env, source, name, label_tag) else {
                continue;
            };
            if !resolves_to(env, &id, &source.provider, &source.base_url, &id)
                || !seen.insert(id.clone())
            {
                continue;
            }
            let (ready, credential_source, unready) = ready
                .get_or_insert_with(|| provider_ready(env, &id))
                .clone();
            models.push(ReadyModel {
                model: KnownModel {
                    id,
                    provider: source.provider.clone(),
                    label,
                },
                ready: ready && (!mesh || source.reachable),
                unready,
                effort_levels: Vec::new(),
                credential_source,
            });
        }
    }
    models
}

/// How a bare model id that [`catalog_model`] does not know maps onto this
/// daemon's configured local, OpenAI-compatible and mesh endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BareLocalModel {
    /// Nothing local routes to it or lists it.
    NotServed,
    /// The local route the bare id already takes in this daemon: the pair a
    /// session pin stores.
    Route(KnownModel),
    /// Served, but not where the bare id routes: the qualified ids that select
    /// it, in discovery order.
    NeedsQualifiedId(Vec<String>),
}

/// Resolve a bare model id that [`catalog_model`] does not know to the pair a
/// session pin stores. `GET /v1/models` lists a discovered model with a bare
/// `id` (`<name>`, or `<name>@<peer>` on a mesh peer), so a client may send
/// that id back.
///
/// The bare id is pinned only as the local route [`resolve_model_selection`]
/// already gives it in `env`, which is also where a turn carrying the same
/// bare `model_id` runs; a pin on any other endpoint would disagree with the
/// turn. As with a qualified id, discovery can veto that route (its endpoint
/// answered and does not serve the model) but an endpoint with no usable
/// listing cannot. A bare id that routes elsewhere, or nowhere, while a
/// configured endpoint serves it gets that endpoint's qualified ids instead.
pub fn discovered_bare_model(
    env: &ProviderEnv,
    name: &str,
    discovered: &[DiscoveredLocalModels],
) -> BareLocalModel {
    if !local_model_name(name) {
        return BareLocalModel::NotServed;
    }
    let mut probe = env.clone();
    probe.vars.insert("OCEAN_MODEL".into(), name.into());
    if let Ok(selection) = resolve_model_selection(&probe) {
        let local = matches!(
            selection.provider,
            ProviderId::OpenAiCompatible
                | ProviderId::Mesh
                | ProviderId::Ollama
                | ProviderId::LlamaCpp
        );
        let provider = selection.provider.as_str();
        let id = format!("{provider}/{}", selection.model);
        if local
            && matches!(
                check_local_selection(env, name, discovered),
                LocalSelectionCheck::Served | LocalSelectionCheck::Unverified
            )
            && resolves_to(env, &id, provider, &selection.base_url, &selection.model)
        {
            if let Some(known) = catalog_model(&id) {
                return BareLocalModel::Route(known);
            }
        }
    }
    let mut candidates = Vec::new();
    for source in discovered {
        if !source
            .models
            .iter()
            .chain(&source.unverified)
            .any(|model| model == name)
        {
            continue;
        }
        let Some((model_id, _)) = discovered_names(env, source, name, name) else {
            continue;
        };
        let id = format!("{}/{model_id}", source.provider);
        if resolves_to(env, &id, &source.provider, &source.base_url, &model_id)
            && !candidates.contains(&id)
        {
            candidates.push(id);
        }
    }
    if candidates.is_empty() {
        BareLocalModel::NotServed
    } else {
        BareLocalModel::NeedsQualifiedId(candidates)
    }
}

/// Outcome of checking a requested selection against discovered local models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalSelectionCheck {
    /// The selection does not route to a discovered endpoint (a catalog model,
    /// or one that fails to resolve); the normal resolver decides.
    NotLocal,
    /// Served by its endpoint, or named explicitly by the operator.
    Served,
    /// The endpoint answered and does not serve this model with tool calls.
    NotServed {
        provider: String,
        base_url: String,
        model: String,
    },
    /// The endpoint has no usable discovery result, so nothing can be said.
    Unverified,
}

/// Check whether selecting `spec` would route to a discovered endpoint that
/// does not actually serve it. `discovered` holds one entry per endpoint that
/// has a usable model list; an endpoint that is down has none and yields
/// [`LocalSelectionCheck::Unverified`].
pub fn check_local_selection(
    env: &ProviderEnv,
    spec: &str,
    discovered: &[DiscoveredLocalModels],
) -> LocalSelectionCheck {
    let mut probe = env.clone();
    probe.vars.insert("OCEAN_MODEL".into(), spec.trim().into());
    let Ok(selection) = resolve_model_selection(&probe) else {
        return LocalSelectionCheck::NotLocal;
    };
    let provider = selection.provider.as_str();
    let configured_var = match selection.provider {
        ProviderId::OpenAiCompatible | ProviderId::Mesh => None,
        ProviderId::Ollama | ProviderId::LlamaCpp => LOCAL_PROVIDERS
            .iter()
            .find(|(id, _, _, _)| *id == selection.provider)
            .map(|(_, models_var, _, _)| *models_var),
        _ => return LocalSelectionCheck::NotLocal,
    };
    let Some(source) = discovered.iter().find(|source| {
        source.provider == provider && same_base_url(&source.base_url, &selection.base_url)
    }) else {
        return LocalSelectionCheck::Unverified;
    };
    let operator_named = configured_var.is_some_and(|models_var| {
        env.get(models_var)
            .unwrap_or_default()
            .split(',')
            .any(|name| name.trim() == selection.model)
    });
    let served_id = if selection.provider == ProviderId::Mesh {
        mesh_wire_model(&selection.model)
    } else {
        selection.model.as_str()
    };
    if operator_named || source.models.iter().any(|model| model == served_id) {
        LocalSelectionCheck::Served
    } else if source.unverified.iter().any(|model| model == served_id) {
        LocalSelectionCheck::Unverified
    } else {
        LocalSelectionCheck::NotServed {
            provider: provider.into(),
            base_url: selection.base_url,
            model: selection.model,
        }
    }
}

/// Whether a local, OpenAI-compatible or mesh selection is in its endpoint's
/// current listing. `Some(false)` only when the endpoint answered on its latest
/// refresh and does not list the model, so a picker can hide a route that
/// would fail (an operator-named tag the server never pulled, a model that was
/// deleted). `None` for non-local selections and endpoints with no fresh
/// listing: nothing can be said, so nothing is hidden.
pub fn local_route_listed(
    env: &ProviderEnv,
    spec: &str,
    discovered: &[DiscoveredLocalModels],
) -> Option<bool> {
    let mut probe = env.clone();
    probe.vars.insert("OCEAN_MODEL".into(), spec.trim().into());
    let selection = resolve_model_selection(&probe).ok()?;
    if !matches!(
        selection.provider,
        ProviderId::Ollama | ProviderId::LlamaCpp | ProviderId::OpenAiCompatible | ProviderId::Mesh
    ) {
        return None;
    }
    let source = discovered.iter().find(|source| {
        source.provider == selection.provider.as_str()
            && same_base_url(&source.base_url, &selection.base_url)
    })?;
    if !source.reachable {
        return None;
    }
    let served_id = if selection.provider == ProviderId::Mesh {
        mesh_wire_model(&selection.model)
    } else {
        selection.model.as_str()
    };
    if source.unverified.iter().any(|model| model == served_id) {
        return None;
    }
    Some(source.models.iter().any(|model| model == served_id))
}

/// An env OpenAI key on a daemon whose `OCEAN_OPENAI_BASE_URL` names another
/// host is that endpoint's key (often a placeholder such as `ollama`). It is
/// not evidence of an api.openai.com credential, which is where `openai`
/// routes are sent.
fn openai_env_key_belongs_to_compatible_endpoint(
    env: &ProviderEnv,
    source: Option<&CredentialSource>,
) -> bool {
    matches!(source, Some(CredentialSource::Env { .. }))
        && env
            .setting("OCEAN_OPENAI_BASE_URL")
            .is_some_and(|url| base_url_host(url) != base_url_host(OPENAI_BASE_URL))
}

/// Source label for a resolved credential. Never contains the credential value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialSource {
    Env {
        name: String,
    },
    OceanAuthFile {
        path: String,
    },
    /// Codex CLI auth JSON (`OCEAN_CODEX_AUTH_FILE` / selected home `.codex/auth.json`),
    /// used as a fallback when the Ocean `openai-codex` OAuth block is absent or
    /// expired.
    CodexCliAuthFile {
        path: String,
    },
    ClaudeCodeKeychain,
    ClaudeCodeCliAuthFile {
        path: String,
    },
    LoginHub,
    NotRequired,
}

/// Non-secret credential kind: a regular API key vs an OAuth bearer token.
/// Lets Ocean pick a wire auth method (x-api-key vs Authorization: Bearer)
/// without inspecting the secret. See [`ResolvedCredential::kind`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    ApiKey,
    OAuthBearer,
}

/// Secret-bearing credential wrapper. Debug/Display intentionally redact.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Option<Self> {
        let value = value.into();
        (!value.trim().is_empty()).then_some(Self(value))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Resolved provider credential plus non-secret source label.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedCredential {
    pub secret: SecretString,
    pub source: CredentialSource,
    /// How this credential authenticates on the wire — API key vs OAuth bearer.
    pub kind: CredentialKind,
}

impl fmt::Debug for ResolvedCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedCredential")
            .field("secret", &self.secret)
            .field("source", &self.source)
            .field("kind", &self.kind)
            .finish()
    }
}

/// Resolved model/provider selection before credential lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSelection {
    pub provider: ProviderId,
    pub model: String,
    pub base_url: String,
    pub context_window: u32,
    pub max_output_tokens: u32,
}

/// Full runtime provider config for Ocean callers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderConfig {
    pub selection: ModelSelection,
    pub credential: Option<ResolvedCredential>,
    pub hub: Option<HubRoute>,
    /// ChatGPT account id, present only for the Codex OAuth provider. Sent as
    /// the `chatgpt-account-id` request header. Non-secret.
    pub account_id: Option<String>,
}

impl ProviderConfig {
    pub fn readiness(&self) -> ProviderReadiness {
        provider_readiness(
            self,
            native_cli::native_cli_status(&self.selection.provider),
        )
    }

    /// Readiness for status displays. Turns use configuration-only readiness
    /// so explicit requests can re-prove availability.
    pub fn readiness_with_refusals(&self, refusals: &RefusalProjection) -> ProviderReadiness {
        let mut readiness = self.readiness();
        if readiness.ok {
            if let Some(details) = refusals.for_config(self) {
                readiness.ok = false;
                readiness.unready = details;
            }
        }
        readiness
    }
}

fn provider_readiness(
    config: &ProviderConfig,
    native_status: NativeCliStatus,
) -> ProviderReadiness {
    let credential_present = config.credential.is_some();
    let credential_source = config.credential.as_ref().map(|cred| cred.source.clone());
    let credential_kind = config.credential.as_ref().map(|cred| cred.kind.clone());
    let native = matches!(
        config.selection.provider,
        ProviderId::Grok | ProviderId::Cursor | ProviderId::Antigravity
    );
    let ok = if let Some(hub) = &config.hub {
        credential_present && login_hub::healthy(&hub.base_url)
    } else if native {
        native_status.is_ready()
    } else {
        credential_present || !config.selection.provider.requires_credential()
    };
    let error = if ok {
        None
    } else if let Some(hub) = &config.hub {
        Some(ProviderConfigError::LoginHubUnavailable {
            url: hub.base_url.clone(),
            missing_key: !credential_present,
        })
    } else if native_status == NativeCliStatus::Unauthenticated {
        Some(ProviderConfigError::NativeCliUnauthenticated {
            provider: config.selection.provider.as_str().to_string(),
        })
    } else if native_status == NativeCliStatus::OutOfCredit {
        Some(ProviderConfigError::NativeCliOutOfCredit {
            provider: config.selection.provider.as_str().to_string(),
        })
    } else if native {
        Some(ProviderConfigError::NativeCliUnavailable {
            provider: config.selection.provider.as_str().to_string(),
        })
    } else {
        Some(ProviderConfigError::MissingCredential {
            provider: config.selection.provider.as_str().to_string(),
        })
    };
    let unready = match &error {
        Some(ProviderConfigError::MissingCredential { .. }) => UnreadyReason::NoCredential.into(),
        Some(ProviderConfigError::NativeCliUnauthenticated { .. }) => {
            UnreadyReason::Unauthenticated.into()
        }
        Some(ProviderConfigError::NativeCliOutOfCredit { .. }) => {
            UnreadyReason::QuotaExhausted.into()
        }
        Some(ProviderConfigError::NativeCliUnavailable { .. }) => {
            UnreadyReason::CliUnavailable.into()
        }
        Some(ProviderConfigError::LoginHubUnavailable { .. }) => {
            UnreadyReason::LoginHubUnavailable.into()
        }
        _ => UnreadyDetails::default(),
    };
    ProviderReadiness {
        ok,
        provider: config.selection.provider.clone(),
        model: config.selection.model.clone(),
        base_url_host: base_url_host(
            config
                .hub
                .as_ref()
                .map_or(&config.selection.base_url, |hub| &hub.base_url),
        ),
        credential_present,
        credential_source,
        credential_kind,
        error,
        unready,
    }
}

/// Non-secret readiness status suitable for daemon APIs/logs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderReadiness {
    pub ok: bool,
    pub provider: ProviderId,
    pub model: String,
    pub base_url_host: String,
    pub credential_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_source: Option<CredentialSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_kind: Option<CredentialKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ProviderConfigError>,
    #[serde(flatten)]
    pub unready: UnreadyDetails,
}

/// Structured provider/auth configuration errors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProviderConfigError {
    UnknownModel {
        model: String,
    },
    /// No model was selected anywhere — no `OCEAN_MODEL`, no persisted choice.
    /// The daemon never picks a model for you; you set it.
    NoModelSelected,
    MissingBaseUrl {
        provider: String,
    },
    MissingCredential {
        provider: String,
    },
    LoginHubUnavailable {
        url: String,
        missing_key: bool,
    },
    NativeCliUnavailable {
        provider: String,
    },
    NativeCliUnauthenticated {
        provider: String,
    },
    NativeCliOutOfCredit {
        provider: String,
    },
    InvalidAuthFile {
        path: String,
        message: String,
    },
}

impl fmt::Display for ProviderConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownModel { model } => write!(f, "unknown model '{model}'"),
            Self::NoModelSelected => write!(
                f,
                "no model selected — set OCEAN_MODEL or pick one via POST /v1/model \
                 (the daemon never defaults to a model for you)"
            ),
            Self::MissingBaseUrl { provider } => {
                write!(f, "missing base URL for provider {provider}")
            }
            Self::MissingCredential { provider } => {
                write!(f, "missing credential for provider {provider}")
            }
            Self::LoginHubUnavailable { url, missing_key } => {
                let reason = if *missing_key {
                    "missing operator key"
                } else {
                    "health check failed"
                };
                write!(f, "login hub {url}: {reason}")
            }
            Self::NativeCliUnavailable { provider } => {
                write!(f, "native {provider} CLI executable is unavailable")
            }
            Self::NativeCliUnauthenticated { provider } => {
                write!(f, "native {provider} CLI is not signed in")
            }
            Self::NativeCliOutOfCredit { provider } => {
                write!(f, "native {provider} CLI usage balance is exhausted")
            }
            Self::InvalidAuthFile { path, message } => {
                write!(f, "invalid Ocean auth file {path}: {message}")
            }
        }
    }
}

impl std::error::Error for ProviderConfigError {}

/// Environment snapshot used for deterministic, unit-testable resolution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderEnv {
    pub vars: BTreeMap<String, String>,
    pub auth_file: Option<PathBuf>,
    /// Codex CLI auth JSON path (`OCEAN_CODEX_AUTH_FILE`, else
    /// selected home `.codex/auth.json`). Windows falls back to USERPROFILE.
    /// Fallback credential source for `openai-codex`
    /// when the Ocean auth-file OAuth block is absent or expired.
    pub codex_auth_file: Option<PathBuf>,
}

impl ProviderEnv {
    pub fn from_process() -> Self {
        Self {
            vars: std::env::vars().collect(),
            auth_file: std::env::var_os("OCEAN_AUTH_FILE")
                .map(PathBuf::from)
                .or_else(default_ocean_auth_file),
            codex_auth_file: default_codex_auth_file(),
        }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.vars.get(key).map(String::as_str)
    }

    /// The trimmed value of an operator setting. A blank one counts as unset.
    fn setting(&self, key: &str) -> Option<&str> {
        self.get(key)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }
}

/// Resolve full provider config from the current process environment.
pub fn resolve_provider_config_from_env() -> Result<ProviderConfig, ProviderConfigError> {
    resolve_provider_config(&ProviderEnv::from_process())
}

/// Resolve a single provider's credential from the current process
/// environment — env names first, then the Ocean auth file — without pulling
/// the full model-selection config. Public entry for non-turn features that
/// need a raw provider credential, e.g. the daemon's Realtime voice
/// client-secret mint (voice phases 2/3): the browser never holds the key,
/// the daemon resolves it here and mints an ephemeral upstream secret.
pub fn resolve_credential_from_env(
    provider: &ProviderId,
) -> Result<Option<ResolvedCredential>, ProviderConfigError> {
    resolve_credential_for_env(&ProviderEnv::from_process(), provider)
}

/// Resolve a single provider's credential against an explicit environment
/// snapshot, through exactly the chain [`resolve_credential_from_env`] runs.
/// For daemon features that already hold the daemon's provider environment
/// (the login hub relay) so a pinned test environment resolves the same way.
pub fn resolve_credential_for_env(
    env: &ProviderEnv,
    provider: &ProviderId,
) -> Result<Option<ResolvedCredential>, ProviderConfigError> {
    resolve_credential(env, provider)
}

/// Token-free, path-free origin of the credential currently selected by the
/// runtime resolver. This projection never carries environment names or tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialOrigin {
    Env,
    OceanAuthFile,
    CodexCliAuthFile,
    ClaudeCodeCliAuthFile,
    ClaudeCodeKeychain,
    NotRequired,
}

/// Fixed failure for token-free provenance queries; no paths or parse details.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CredentialOriginUnavailable;

/// Resolve only credential provenance using exactly the runtime's precedence.
/// Call on a blocking worker: native lookup and auth-file reads are synchronous.
/// The credential is discarded inside this crate and never returned.
pub fn resolve_credential_origin(
    env: &ProviderEnv,
    provider: &ProviderId,
) -> Result<Option<CredentialOrigin>, CredentialOriginUnavailable> {
    resolve_credential(env, provider)
        .map_err(|_| CredentialOriginUnavailable)
        .map(|credential| {
            credential.and_then(|credential| {
                Some(match credential.source {
                    CredentialSource::Env { .. } => CredentialOrigin::Env,
                    CredentialSource::OceanAuthFile { .. } => CredentialOrigin::OceanAuthFile,
                    CredentialSource::CodexCliAuthFile { .. } => CredentialOrigin::CodexCliAuthFile,
                    CredentialSource::ClaudeCodeCliAuthFile { .. } => {
                        CredentialOrigin::ClaudeCodeCliAuthFile
                    }
                    CredentialSource::ClaudeCodeKeychain => CredentialOrigin::ClaudeCodeKeychain,
                    CredentialSource::NotRequired => CredentialOrigin::NotRequired,
                    CredentialSource::LoginHub => return None,
                })
            })
        })
}

/// Resolve the xAI API key for voice STT/TTS (voice phase 4). The daemon owns
/// the key so the surface never holds it. Resolution order: env `XAI_API_KEY`,
/// then the Ocean auth file `xai` block (providers/xai/api_key, xai/api_key,
/// xai/key) via the same `ProviderEnv` path the Realtime credential uses so a
/// custom `OCEAN_AUTH_FILE` is honored. Resolved per-request so key rotation
/// needs no daemon restart.
pub fn resolve_xai_api_key() -> Option<String> {
    resolve_credential(&ProviderEnv::from_process(), &ProviderId::Xai)
        .ok()
        .flatten()
        .map(|credential| credential.secret.expose().to_owned())
}

/// Resolve the API key dedicated to OpenAI Realtime voice. This intentionally
/// does not inspect the ordinary `openai` provider block or Codex OAuth: voice
/// credentials must never change, inherit, or masquerade as agent-model auth.
/// Resolution order is the voice-specific env aliases, then the
/// `openai-realtime` auth-file block. Resolved per request for key rotation.
pub fn resolve_openai_realtime_api_key() -> Option<String> {
    let env = ProviderEnv::from_process();
    resolve_openai_realtime_api_key_from_env(&env)
}

fn resolve_openai_realtime_api_key_from_env(env: &ProviderEnv) -> Option<String> {
    for name in ["OCEAN_OPENAI_REALTIME_API_KEY", "OPENAI_REALTIME_API_KEY"] {
        if let Some(key) = env.setting(name) {
            return Some(key.to_string());
        }
    }
    let path = env.auth_file.as_ref()?;
    let json = read_auth_json(path).ok()?;
    auth_file_key(&json, "openai-realtime").map(str::to_string)
}

/// Resolve the bearer token the daemon presents to the browser pool (the
/// service that leases each session its own browser computer). Resolution
/// order: env `OCEAN_BROWSER_POOL_TOKEN`, then the Ocean auth file
/// `browser-pool` block (`api_key` or `key`). Resolved per request so rotating
/// the token needs no daemon restart. It is not a model credential and never
/// takes part in provider routing.
pub fn resolve_browser_pool_token() -> Option<String> {
    resolve_browser_pool_token_from_env(&ProviderEnv::from_process())
}

fn resolve_browser_pool_token_from_env(env: &ProviderEnv) -> Option<String> {
    if let Some(token) = env.setting("OCEAN_BROWSER_POOL_TOKEN") {
        return Some(token.to_string());
    }
    let json = read_auth_json(env.auth_file.as_ref()?).ok()?;
    auth_file_key(&json, "browser-pool").map(str::to_string)
}

/// Resolve full provider config from a provided environment snapshot.
pub fn resolve_provider_config(env: &ProviderEnv) -> Result<ProviderConfig, ProviderConfigError> {
    let selection = resolve_model_selection(env)?;
    let credential = resolve_credential(env, &selection.provider)?;
    let (hub, credential) = if credential.is_none() {
        match login_hub::resolve(env, &selection.provider) {
            Some((hub, key)) => match provider_accounts(env, &selection.provider)
                .into_iter()
                .next()
            {
                Some(account) => (None, Some(account.credential)),
                None => (Some(hub), key),
            },
            None => (None, None),
        }
    } else {
        (None, credential)
    };
    let account_id = if matches!(selection.provider, ProviderId::OpenAiCodex) {
        resolve_codex_account_id(env)
    } else {
        None
    };
    Ok(ProviderConfig {
        hub,
        selection,
        credential,
        account_id,
    })
}

// ---------------------------------------------------------------------------
// Provider fallback / failover (OCEAN-275)
// ---------------------------------------------------------------------------
//
// Readiness already tells us whether *the selected* provider can serve a turn,
// but a degraded/credential-missing primary used to just fail the turn — nothing
// routed to a ready alternate. This block resolves an ordered list of ready
// *alternate* providers so a caller (the agent layer) can fail over at SELECTION
// time, and on a connect-failure before any output streamed. It deliberately
// does NOT decide *when* to fail over (that's the agent layer, which owns the
// turn lifecycle and the mid-stream-safety boundary); it only answers "given the
// environment, what ready providers could serve this request, in what order?".

/// Env var holding the ordered fallback list (OCEAN-275), comma-separated model
/// aliases — e.g. `claude-sonnet-5-6,gpt-6-astra,deepseek-v4-pro`. Each alias is
/// resolved through the same [`resolve_provider_config`] path as a primary
/// selection, so anything valid for `OCEAN_MODEL` is valid here. Unset ⇒
/// [`DEFAULT_FALLBACK_ORDER`]. Unparseable/unknown entries are skipped (with a
/// warning), never fatal — a typo degrades the list, it doesn't break turns.
/// Mirrors the env-config pattern of `OCEAN_RETRY_*` (OCEAN-259) and the provider
/// timeout knobs (OCEAN-221): config, never code; absent ⇒ a sensible default.
pub const ENV_PROVIDER_FALLBACK: &str = "OCEAN_PROVIDER_FALLBACK";

/// Default cross-provider fallback order when [`ENV_PROVIDER_FALLBACK`] is unset.
///
/// One representative model alias per real, credential-backed provider, ordered
/// most- to least-capable. Only the entries whose credential is actually present
/// in the environment survive [`fallback_candidates`]; the rest are silently
/// unavailable. `Fake` is intentionally excluded — failing a production turn over
/// to a canned echo would hide an outage rather than route around it (an operator
/// who wants that can still list `fake` explicitly in the env override).
///
/// Each entry must be a model the provider's subscription route still serves:
/// a failover to a retired id turns an outage into a second, misleading error
/// (`gpt-5.4` is refused for ChatGPT-account Codex, which is how an Anthropic
/// rate limit surfaced as "The 'gpt-5.4' model is not supported").
pub const DEFAULT_FALLBACK_ORDER: &[&str] = &[
    "claude-sonnet-5-6",  // claude-code oauth
    "gpt-6-astra",        // openai-codex
    "deepseek-flash",     // deepseek: the cheap model; pro is opt-in only
    "gemini-4-hydrogen",  // google
    "kimi-k3.1-pro",      // kimi
    "MiniMax-M3.1-Flash", // minimax
];

/// Parse the configured fallback order into a list of model aliases.
///
/// Returns the [`ENV_PROVIDER_FALLBACK`] entries (trimmed, empties dropped) when
/// set and non-empty, otherwise [`DEFAULT_FALLBACK_ORDER`]. A set-but-blank value
/// (e.g. `OCEAN_PROVIDER_FALLBACK=""` or all-commas) falls back to the default
/// rather than yielding an empty list, so an exported-but-empty var can never
/// silently disable failover.
fn fallback_order(env: &ProviderEnv) -> Vec<String> {
    if let Some(raw) = env.get(ENV_PROVIDER_FALLBACK) {
        let parsed: Vec<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }
    DEFAULT_FALLBACK_ORDER
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// Whether a failed primary may use a Claude subscription fallback, even if
/// its renewable login is currently expired. Shares the normal fallback policy.
pub fn has_claude_fallback(env: &ProviderEnv, primary: &ModelSelection) -> bool {
    has_claude_fallback_matching(env, primary, |_| true)
}

/// Check for a renewable Claude fallback that the turn permits. A Claude
/// primary and any local route (see [`is_local_selection`]) never has one.
pub fn has_claude_fallback_matching(
    env: &ProviderEnv,
    primary: &ModelSelection,
    permits: impl Fn(&ModelSelection) -> bool,
) -> bool {
    if primary.provider == ProviderId::ClaudeCode || is_local_selection(primary) {
        return false;
    }
    fallback_order(env).iter().any(|alias| {
        let mut probe = env.clone();
        probe.vars.remove("OCEAN_PROVIDER");
        probe.vars.insert("OCEAN_MODEL".into(), alias.clone());
        resolve_model_selection(&probe)
            .is_ok_and(|c| c.provider == ProviderId::ClaudeCode && permits(&c))
    })
}

/// Resolve the ordered list of **ready alternate** provider configs for failover.
///
/// Walks the configured [`fallback_order`], resolving each model alias against the
/// same `env` snapshot the primary used (so credentials line up), and keeps only
/// configs that are *ready* (`readiness().ok` — credential present, or the
/// provider needs none). The result is:
/// - deduped by [`ProviderId`] (first ready alias per provider wins), since two
///   aliases on the same degraded provider are not independent failover targets;
/// - excludes `exclude_provider` (the primary), so we never "fail over" to the
///   same provider that just failed.
///
/// An alias that doesn't resolve (unknown model, missing base url) is skipped — a
/// bad fallback entry must not break the turn (the agent layer logs the overall
/// failover decision; this crate stays dependency-light and silent). The returned
/// vec is in priority order; an empty vec means "no ready alternate exists".
pub fn fallback_candidates(
    env: &ProviderEnv,
    exclude_provider: &ProviderId,
) -> Vec<ProviderConfig> {
    fallback_candidates_matching(env, exclude_provider, false, |_| true)
}

fn fallback_candidates_matching(
    env: &ProviderEnv,
    exclude_provider: &ProviderId,
    hub_unavailable: bool,
    permits: impl Fn(&ModelSelection) -> bool,
) -> Vec<ProviderConfig> {
    // An unavailable local service must never send its session history to a hosted model.
    if matches!(
        exclude_provider,
        ProviderId::Ollama | ProviderId::LlamaCpp | ProviderId::Mesh
    ) {
        return Vec::new();
    }
    let refusals = RefusalProjection::for_env(env);
    let mut out: Vec<ProviderConfig> = Vec::new();
    let order = fallback_order(env);
    let additional_local_logins = hub_unavailable
        .then(|| model_routes().into_iter().map(|route| route.id))
        .into_iter()
        .flatten();
    for (alias, require_credential) in order
        .into_iter()
        .map(|alias| (alias, false))
        .chain(additional_local_logins.map(|alias| (alias, true)))
    {
        // Resolve this alias as if it were the selected model: same env, so the
        // OCEAN_MODEL override is the only thing that changes.
        let mut alias_env = env.clone();
        alias_env
            .vars
            .insert("OCEAN_MODEL".to_string(), alias.clone());
        // A fallback alias must route purely on the alias itself, not inherit an
        // OCEAN_PROVIDER pin meant for the primary (which would force every
        // candidate onto the same provider and defeat failover).
        alias_env.vars.remove("OCEAN_PROVIDER");
        let Ok(config) = resolve_provider_config(&alias_env) else {
            // Unknown model / missing base url for this entry — skip it.
            continue;
        };
        let provider = config.selection.provider.clone();
        if &provider == exclude_provider
            || (hub_unavailable && config.hub.is_some())
            || (require_credential && config.credential.is_none())
            || out.iter().any(|c| c.selection.provider == provider)
            || !permits(&config.selection)
        {
            continue;
        }
        if !config.readiness_with_refusals(&refusals).ok {
            // Not ready (e.g. its own credential is missing) — not a usable
            // failover target right now. Skip silently; this is the common,
            // expected case for providers the operator hasn't configured.
            continue;
        }
        out.push(config);
    }
    out
}

/// Env var holding local routes a failed local route falls back to, in order,
/// comma-separated: e.g. `mesh/qwen4:35b@studio,ollama/qwen4:35b`. A local or
/// mesh turn never falls back to a hosted model (its history stays on the
/// operator's machines), so without this a stuck local engine only fails.
/// Entries that are not a local route (see [`is_local_selection`]) are ignored,
/// so a hosted route can never be named here by mistake.
pub const ENV_LOCAL_FALLBACK: &str = "OCEAN_LOCAL_FALLBACK";

fn is_local_provider(provider: &ProviderId) -> bool {
    matches!(
        provider,
        ProviderId::Ollama | ProviderId::LlamaCpp | ProviderId::Mesh
    )
}

/// Whether `base_url` is a server on the operator's own network: this machine,
/// a private, link-local or tailnet address, or a name that public DNS does not
/// serve. The same rule as `own_network_url` in `ocean-protocol`, whose tests
/// hold the two together.
fn own_network_url(base_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    // The parser has already normalised numeric spellings; brackets remain on IPv6.
    match host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => own_network_ipv4(ip),
        Ok(std::net::IpAddr::V6(ip)) => match ip.to_ipv4_mapped() {
            Some(ip) => own_network_ipv4(ip),
            None => {
                ip.is_loopback()
                    || ip.is_unspecified()
                    || ip.is_unique_local()
                    || ip.is_unicast_link_local()
            }
        },
        Err(_) => {
            let name = host.trim_end_matches('.');
            !name.contains('.')
                || [
                    ".localhost",
                    ".local",
                    ".lan",
                    ".internal",
                    ".home.arpa",
                    ".ts.net",
                ]
                .iter()
                .any(|suffix| name.ends_with(suffix))
        }
    }
}

fn own_network_ipv4(ip: std::net::Ipv4Addr) -> bool {
    // 100.64.0.0/10 is shared address space, which tailnets use.
    let shared = ip.octets()[0] == 100 && ip.octets()[1] & 0b1100_0000 == 0b0100_0000;
    ip.is_loopback() || ip.is_unspecified() || ip.is_private() || ip.is_link_local() || shared
}

/// A route that stays on the operator's machines: the named local engines, the
/// mesh, and an `openai-compatible` server on their own network. Its history
/// must never be sent to a hosted model.
pub fn is_local_selection(selection: &ModelSelection) -> bool {
    is_local_provider(&selection.provider)
        || (selection.provider == ProviderId::OpenAiCompatible
            && own_network_url(&selection.base_url))
}

/// [`fallback_candidates`] for the route that failed. A local or mesh route
/// gets only the other local routes in [`ENV_LOCAL_FALLBACK`] (never the same
/// route, never a hosted model); every other route keeps the hosted policy.
pub fn fallback_candidates_for(env: &ProviderEnv, failed: &ModelSelection) -> Vec<ProviderConfig> {
    fallback_candidates_for_matching(env, failed, |_| true)
}

/// Filter routes before deduplication so an earlier disallowed model cannot
/// hide an allowed model from the same alternate provider.
pub fn fallback_candidates_for_matching(
    env: &ProviderEnv,
    failed: &ModelSelection,
    permits: impl Fn(&ModelSelection) -> bool,
) -> Vec<ProviderConfig> {
    if !is_local_selection(failed) {
        return fallback_candidates_matching(env, &failed.provider, false, permits);
    }
    let Some(raw) = env.get(ENV_LOCAL_FALLBACK) else {
        return Vec::new();
    };
    let mut out: Vec<ProviderConfig> = Vec::new();
    for alias in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let mut alias_env = env.clone();
        alias_env
            .vars
            .insert("OCEAN_MODEL".to_string(), alias.to_string());
        alias_env.vars.remove("OCEAN_PROVIDER");
        let Ok(config) = resolve_provider_config(&alias_env) else {
            continue;
        };
        let selection = &config.selection;
        if !is_local_selection(selection)
            || !permits(selection)
            || (selection.provider == failed.provider
                && selection.model == failed.model
                && (selection.provider != ProviderId::OpenAiCompatible
                    || selection.base_url == failed.base_url))
            || !config.readiness().ok
            || out.iter().any(|c| c.selection == *selection)
        {
            continue;
        }
        out.push(config);
    }
    out
}

/// Resolve fallbacks for a turn, widening the search to other local logins
/// if the selected hub cannot serve it. Per-agent policy still filters routes.
pub fn turn_fallback_candidates(
    env: &ProviderEnv,
    failed: &ProviderConfig,
    permits: impl Fn(&ModelSelection) -> bool,
) -> Vec<ProviderConfig> {
    // A local route never widens to hosted logins, whatever hub it has.
    if failed.hub.is_some() && !failed.readiness().ok && !is_local_selection(&failed.selection) {
        fallback_candidates_matching(env, &failed.selection.provider, true, permits)
    } else {
        fallback_candidates_for_matching(env, &failed.selection, permits)
    }
}

/// Resolve the single best ready alternate provider for failover, or `None` when
/// every configured fallback is unavailable.
///
/// Thin convenience over [`fallback_candidates`] returning just the first (
/// highest-priority) ready alternate. The agent layer uses this both at
/// selection time (primary not ready) and after a connect-failure (primary
/// returned an availability error before streaming any output).
pub fn resolve_fallback_config(
    env: &ProviderEnv,
    exclude_provider: &ProviderId,
) -> Option<ProviderConfig> {
    fallback_candidates(env, exclude_provider)
        .into_iter()
        .next()
}

// ---------------------------------------------------------------------------
// Backup accounts for one provider
// ---------------------------------------------------------------------------
//
// Someone with two Codex (or GLM, or Claude) plans wants the second to take
// over when the first runs out. Each extra login is a block in the Ocean auth
// file named `<block>#<label>` next to the primary block, for example
// `openai-codex#2` beside `openai-codex`, in the same shape as the primary.
// Codex also accepts extra Codex CLI homes through
// `OCEAN_CODEX_BACKUP_AUTH_FILES` (a path list of `auth.json` files). The agent
// layer decides when to switch; this only lists what exists, in order.

/// Label of the account selected by the normal credential precedence.
pub const PRIMARY_ACCOUNT: &str = "main";

/// Path list of extra Codex CLI `auth.json` files used as backup accounts.
pub const ENV_CODEX_BACKUP_AUTH_FILES: &str = "OCEAN_CODEX_BACKUP_AUTH_FILES";

/// One usable login for a provider. `label` is non-secret and safe to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderAccount {
    pub label: String,
    pub credential: ResolvedCredential,
    /// ChatGPT account id for Codex logins; `None` elsewhere.
    pub account_id: Option<String>,
}

/// The auth-file block a provider's primary login lives in; backups use
/// `<block>#<label>`.
pub fn account_block(provider: &ProviderId) -> &'static str {
    match provider {
        ProviderId::OpenAiCodex => "openai-codex",
        ProviderId::ClaudeCode => "claude-code",
        ProviderId::OpenAiChatGpt => "openai-chatgpt",
        other => other.as_str(),
    }
}

fn provider_uses_oauth_blocks(provider: &ProviderId) -> bool {
    matches!(
        provider,
        ProviderId::OpenAiCodex | ProviderId::ClaudeCode | ProviderId::OpenAiChatGpt
    )
}

/// Order labels so `2` comes before `10`, and numbers before names.
fn account_label_order(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(x), Ok(y)) => x.cmp(&y),
        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
        (Err(_), Err(_)) => a.cmp(b),
    }
}

/// Every usable login for `provider`, primary first, then backups in label
/// order. Logins whose token is missing or expired are left out, and a login
/// that repeats an earlier one's token is listed once. Empty when the provider
/// needs no credential or none is usable.
pub fn provider_accounts(env: &ProviderEnv, provider: &ProviderId) -> Vec<ProviderAccount> {
    if !provider.requires_credential() {
        return Vec::new();
    }
    let mut out: Vec<ProviderAccount> = Vec::new();
    // Labels are the account identity for cooldowns, so they must be unique:
    // a repeated label (two CLI homes in folders of the same name, or a CLI
    // folder named like an auth-file label) gets `-2`, `-3`, ... appended.
    let push = |out: &mut Vec<ProviderAccount>, mut account: ProviderAccount| {
        if out
            .iter()
            .any(|seen| seen.credential.secret.expose() == account.credential.secret.expose())
        {
            return;
        }
        let base = account.label.clone();
        let mut n = 2;
        while out.iter().any(|seen| seen.label == account.label) {
            account.label = format!("{base}-{n}");
            n += 1;
        }
        out.push(account);
    };
    if let Ok(Some(credential)) = resolve_credential(env, provider) {
        let account_id = matches!(provider, ProviderId::OpenAiCodex)
            .then(|| resolve_codex_account_id(env))
            .flatten();
        push(
            &mut out,
            ProviderAccount {
                label: PRIMARY_ACCOUNT.into(),
                credential,
                account_id,
            },
        );
    }

    let block = account_block(provider);
    if let Some(path) = env.auth_file.as_ref().filter(|path| path.exists()) {
        if let Ok(json) = read_auth_json(path) {
            let prefix = format!("{block}#");
            let mut labels: Vec<&str> = json
                .as_object()
                .map(|map| {
                    map.keys()
                        .filter_map(|key| key.strip_prefix(&prefix))
                        .filter(|label| !label.trim().is_empty())
                        .collect()
                })
                .unwrap_or_default();
            labels.sort_by(|a, b| account_label_order(a, b));
            for label in labels {
                let key = format!("{block}#{label}");
                let (token, kind) = if provider_uses_oauth_blocks(provider) {
                    (oauth_access_token(&json, &key), CredentialKind::OAuthBearer)
                } else {
                    (auth_file_key(&json, &key), CredentialKind::ApiKey)
                };
                let Some(secret) = token.and_then(SecretString::new) else {
                    continue;
                };
                let account_id = matches!(provider, ProviderId::OpenAiCodex)
                    .then(|| {
                        json.get(&key)?
                            .get("accountId")?
                            .as_str()
                            .map(str::trim)
                            .filter(|v| !v.is_empty())
                            .map(str::to_string)
                    })
                    .flatten();
                push(
                    &mut out,
                    ProviderAccount {
                        label: label.to_string(),
                        credential: ResolvedCredential {
                            secret,
                            source: CredentialSource::OceanAuthFile {
                                path: path.display().to_string(),
                            },
                            kind,
                        },
                        account_id,
                    },
                );
            }
        }
    }

    if matches!(provider, ProviderId::OpenAiCodex) {
        if let Some(raw) = env.get(ENV_CODEX_BACKUP_AUTH_FILES) {
            for (index, path) in std::env::split_paths(raw).enumerate() {
                if path.as_os_str().is_empty() || !path.exists() {
                    continue;
                }
                let Ok(json) = read_auth_json(&path) else {
                    continue;
                };
                let Some(secret) = json
                    .pointer("/tokens/access_token")
                    .and_then(serde_json::Value::as_str)
                    .and_then(SecretString::new)
                else {
                    continue;
                };
                let account_id = json
                    .pointer("/tokens/account_id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_string);
                let label = path
                    .parent()
                    .and_then(|dir| dir.file_name())
                    .map(|name| name.to_string_lossy().trim_start_matches('.').to_string())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| format!("cli-{}", index + 2));
                push(
                    &mut out,
                    ProviderAccount {
                        label,
                        credential: ResolvedCredential {
                            secret,
                            source: CredentialSource::CodexCliAuthFile {
                                path: path.display().to_string(),
                            },
                            kind: CredentialKind::OAuthBearer,
                        },
                        account_id,
                    },
                );
            }
        }
    }
    out
}

/// Read the ChatGPT account id from the same source that supplied the Codex
/// credential (valid Ocean `openai-codex` OAuth block, else Codex CLI auth
/// JSON), so the account id and the access token always come from the same
/// place. Returns `None` when no Codex auth source is available.
fn resolve_codex_account_id(env: &ProviderEnv) -> Option<String> {
    resolve_codex_auth(env)
        .ok()
        .flatten()
        .and_then(|auth| auth.account_id)
}

/// Codex auth resolved from the best available source: the raw access token, the
/// optional ChatGPT account id, and a non-secret source label. The token and
/// account id always come from the same source so a request never mixes an Ocean
/// OAuth token with a CLI account id (or vice versa).
struct CodexAuth {
    access_token: String,
    account_id: Option<String>,
    source: CredentialSource,
}

/// Resolve Codex auth from the first source with a usable OAuth access token:
/// 1. A valid (non-expired) `openai-codex` OAuth block in the Ocean auth file.
/// 2. The Codex CLI auth JSON at `OCEAN_CODEX_AUTH_FILE` (or
///    selected home `.codex/auth.json` when unset; Windows accepts USERPROFILE); shape
///    `{ "tokens": { "access_token": "...", "account_id": "..." } }`.
///
/// The Ocean auth file is the configured Ocean credential store, so a read or
/// parse failure there is surfaced as [`ProviderConfigError::InvalidAuthFile`];
/// the CLI fallback is best-effort and silently skipped on any error.
fn resolve_codex_auth(env: &ProviderEnv) -> Result<Option<CodexAuth>, ProviderConfigError> {
    // 1. Ocean auth-file `openai-codex` OAuth block.
    if let Some(path) = &env.auth_file {
        if path.exists() {
            let json = read_auth_json(path)?;
            // `oauth_access_token` rejects missing / expired blocks.
            if let Some(token) = oauth_access_token(&json, "openai-codex") {
                let account_id = json
                    .pointer("/openai-codex/accountId")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_string);
                return Ok(Some(CodexAuth {
                    access_token: token.to_string(),
                    account_id,
                    source: CredentialSource::OceanAuthFile {
                        path: path.display().to_string(),
                    },
                }));
            }
        }
    }

    // 2. Codex CLI auth JSON fallback.
    if let Some(path) = &env.codex_auth_file {
        if path.exists() {
            // Best-effort: a malformed CLI file must not break Codex auth.
            if let Ok(json) = read_auth_json(path) {
                if let Some(token) = json
                    .pointer("/tokens/access_token")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                {
                    let account_id = json
                        .pointer("/tokens/account_id")
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(str::to_string);
                    return Ok(Some(CodexAuth {
                        access_token: token.to_string(),
                        account_id,
                        source: CredentialSource::CodexCliAuthFile {
                            path: path.display().to_string(),
                        },
                    }));
                }
            }
        }
    }

    Ok(None)
}

/// A user-selectable model: the canonical id to pass to `OCEAN_MODEL` /
/// `POST /v1/model`, its provider, and a short human label for a picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownModel {
    /// Canonical model id (also a valid alias for selection).
    pub id: String,
    /// Provider this model routes to (e.g. "deepseek", "openai-codex").
    pub provider: String,
    /// Short human-facing label for a dropdown.
    pub label: String,
}

/// Strip transport suffixes from discovered display names, never from wire IDs.
/// Keep variant names intact unless a provider uses a known alternate spelling.
pub fn model_display_label(name: &str) -> &str {
    let mut label = name.trim();
    while let Some((base, suffix)) = label.rsplit_once(" (") {
        if !matches!(
            suffix,
            "coding plan)"
                | "CLI)"
                | "CLI default)"
                | "API)"
                | "Codex)"
                | "ChatGPT)"
                | "Antigravity)"
                | "Claude Code)"
        ) {
            break;
        }
        label = base.trim_end();
    }
    match label {
        "Orchestrator (Neon)" => "Orchestrator Neon",
        _ => label,
    }
}

/// A hosted model this build knows by name.
struct NamedModel {
    /// What the provider is sent, and what clients show as the current model.
    id: &'static str,
    /// Menu text. A model without one is off the menu but still runs, for the
    /// sessions and settings that name it.
    label: Option<&'static str>,
    aliases: &'static [&'static str],
}

const fn on_menu(
    id: &'static str,
    label: &'static str,
    aliases: &'static [&'static str],
) -> NamedModel {
    NamedModel {
        id,
        label: Some(label),
        aliases,
    }
}

const fn off_menu(id: &'static str, aliases: &'static [&'static str]) -> NamedModel {
    NamedModel {
        id,
        label: None,
        aliases,
    }
}

/// Every hosted model Ocean knows by name, in menu order. This is the only
/// list of names: the menu, the resolver and session pins all read it. Limits
/// are in [`model_limits`].
///
/// An id that its provider retired becomes an alias of the model that took its
/// place, so sessions and settings that hold it keep running.
static NAMED_MODELS: &[(ProviderId, &[NamedModel])] = &[
    (
        ProviderId::Grok,
        &[
            on_menu("grok-4.7", "Grok 4.7", &["grok", "grok-auto"]),
            on_menu("grok-4.7-build-fast", "Grok 4.7 Build Fast", &[]),
            on_menu("grok-4.6", "Grok 4.6", &[]),
            on_menu("grok-4.5", "Grok 4.5", &[]),
        ],
    ),
    // Cursor and Antigravity both call their model `auto`. A bare `auto` is
    // Cursor's, which comes first.
    (
        ProviderId::Cursor,
        &[on_menu("auto", "Cursor", &["cursor", "cursor-auto"])],
    ),
    (
        ProviderId::Antigravity,
        &[on_menu(
            "auto",
            "Antigravity",
            &["antigravity", "antigravity-auto"],
        )],
    ),
    (
        ProviderId::DeepSeek,
        &[
            on_menu(
                "deepseek-v4-pro",
                "DeepSeek V4 Pro",
                &["deepseek-pro", "v4-pro"],
            ),
            on_menu(
                "deepseek-flash",
                "DeepSeek V4.1 Flash",
                &[
                    // A bare provider name means the cheap model: pro costs ~5x
                    // per token and must be asked for by name.
                    "deepseek",
                    "deepseek-v4",
                    "deepseek-v4.1-flash",
                    "deepseek-v4-flash",
                    "deepseek-v4-flash-vision-exp",
                    "deepseek-pro-flash",
                    "deepseek-chat",
                    "deepseek-reasoner",
                    "deepseek-r1",
                ],
            ),
        ],
    ),
    (
        ProviderId::OpenAiCodex,
        &[
            on_menu("gpt-6.3-astra", "GPT-6.3 Astra", &[]),
            // The aliases are models that OpenAI took off its plans, each on
            // the replacement it names (none for Spark). An API key keeps
            // them: see the OpenAI rows.
            on_menu(
                "gpt-6.2-sol",
                "GPT-6.2 Sol",
                &["gpt-5.6-sol", "gpt-5.5", "gpt-5.3-codex-spark"],
            ),
            on_menu("gpt-6.2-astra", "GPT-6.2 Astra", &[]),
            on_menu("gpt-6.1-sol", "GPT-6.1 Sol", &[]),
            on_menu("gpt-6.1-terra", "GPT-6.1 Terra", &["gpt-5.6-terra"]),
            on_menu("gpt-6-sol", "GPT-6 Sol", &["gpt-5.4"]),
            on_menu("gpt-6-luna", "GPT-6 Luna", &["gpt-5.4-mini"]),
            on_menu("gpt-6-astra", "GPT-6 Astra", &[]),
            on_menu("gpt-5.6-luna", "GPT-5.6 Luna", &[]),
            on_menu("gpt-reserve", "GPT-Reserve", &[]),
            on_menu("codex-auto-review", "Codex Auto Review", &[]),
        ],
    ),
    (
        ProviderId::OpenAi,
        &[
            on_menu("gpt-4o", "GPT-4o", &[]),
            on_menu("gpt-4o-mini", "GPT-4o Mini", &[]),
            off_menu("gpt-5.6-sol", &[]),
            off_menu("gpt-5.6-terra", &[]),
            off_menu("gpt-5.5", &[]),
            off_menu("gpt-5.4", &[]),
            off_menu("gpt-5.4-mini", &[]),
        ],
    ),
    // A Claude name without a provider uses the Claude Code login, and
    // `anthropic/<id>` an API key. A family name means its newest model.
    (
        ProviderId::ClaudeCode,
        &[
            on_menu(
                "claude-fable-5-2",
                "Claude Fable 5.2",
                &["claude-fable", "cc-fable", "fable"],
            ),
            on_menu("claude-fable-5-1", "Claude Fable 5.1", &[]),
            on_menu(
                "claude-opus-5-6",
                "Claude Opus 5.6",
                &["claude-opus", "cc-opus", "opus"],
            ),
            on_menu(
                "claude-sonnet-5-6",
                "Claude Sonnet 5.6",
                &["claude-sonnet", "cc-sonnet", "sonnet"],
            ),
            on_menu("claude-opus-5-5", "Claude Opus 5.5", &[]),
            on_menu("claude-sonnet-5-5", "Claude Sonnet 5.5", &[]),
            on_menu(
                "claude-haiku-5-5",
                "Claude Haiku 5.5",
                &["claude-haiku", "cc-haiku", "haiku"],
            ),
            off_menu("claude-fable-5", &[]),
            off_menu("claude-opus-5", &[]),
            off_menu("claude-sonnet-5", &[]),
            off_menu("claude-opus-4-8", &[]),
            off_menu("claude-opus-4-7", &[]),
            off_menu("claude-sonnet-4-6", &[]),
            off_menu("claude-haiku-4-5", &[]),
        ],
    ),
    (
        ProviderId::MiniMax,
        &[
            on_menu("MiniMax-M4", "MiniMax M4", &[]),
            on_menu("MiniMax-M4-Highspeed", "MiniMax M4 Highspeed", &[]),
            // MiniMax shut the M2 family down on 2026-11-18 and moved its plans
            // to M3.1 Flash.
            on_menu(
                "MiniMax-M3.1-Flash",
                "MiniMax M3.1 Flash",
                &["minimax", "minimax-m2", "minimax-m2.7"],
            ),
            on_menu("MiniMax-M3", "MiniMax M3", &[]),
        ],
    ),
    (
        ProviderId::KimiCoding,
        &[
            on_menu("k3.1-pro", "Kimi K3.1 Pro", &["kimi-coding", "kimi-code"]),
            on_menu("k3.1-pro-highspeed", "Kimi K3.1 Pro Highspeed", &[]),
            on_menu("k3.2-flash", "Kimi K3.2 Flash", &[]),
            on_menu("kimi-for-coding", "Kimi K2.8 Preview", &[]),
            on_menu("kimi-for-coding-highspeed", "Kimi K2.7 Code Highspeed", &[]),
            off_menu("k3", &[]),
            off_menu("k3-256k", &[]),
        ],
    ),
    (
        ProviderId::Kimi,
        &[
            // The first K2 and moonshot-v1 models are gone.
            on_menu(
                "kimi-k3.1-pro",
                "Kimi K3.1 Pro",
                &["kimi", "kimi-k2", "moonshot-v1"],
            ),
            on_menu("kimi-k3.1-pro-highspeed", "Kimi K3.1 Pro Highspeed", &[]),
            on_menu("kimi-k3", "Kimi K3", &[]),
            // Moonshot retires it at the end of December 2026.
            off_menu("kimi-k2.6", &[]),
        ],
    ),
    (
        ProviderId::Glm,
        &[
            on_menu("glm-5.4", "GLM 5.4", &["glm"]),
            on_menu("glm-5.3-flash", "GLM 5.3 Flash", &[]),
            on_menu("glm-5.3", "GLM 5.3", &[]),
            // The Coding Plan, whose address is the default, has only the
            // models above. The others need Z.AI's metered API.
            off_menu("glm-5.2", &[]),
            off_menu("glm-5.1", &[]),
            off_menu("glm-5-turbo", &[]),
            off_menu("glm-5", &[]),
            off_menu("glm-4.7", &[]),
            off_menu("glm-4.6", &[]),
            off_menu("glm-4.5", &[]),
            off_menu("glm-4.5-air", &[]),
            off_menu("glm-4.5-flash", &[]),
        ],
    ),
    (
        ProviderId::Google,
        &[
            on_menu("gemini-4-neon", "Gemini 4 Neon", &[]),
            on_menu("gemini-4-hydrogen", "Gemini 4 Hydrogen", &["gemini"]),
            // Google sends requests for Argon to Carbon.
            on_menu("gemini-4-carbon", "Gemini 4 Carbon", &["gemini-4-argon"]),
            on_menu("gemini-helium", "Gemini Helium", &["gemini-4-helium"]),
            on_menu("gemini-3.8-flash", "Gemini 3.8 Flash", &[]),
            // Google shut 2.0 Flash down on 2026-06-01 and names 3.6 Flash as
            // its replacement.
            off_menu("gemini-3.6-flash", &["gemini-2.0-flash"]),
        ],
    ),
];

/// Whether two names differ only in case or in how they join words and
/// version numbers: "GLM 5.4", "glm_5_4" and "glm-5.4" are one name.
fn same_name(a: &str, b: &str) -> bool {
    fn folded(name: &str) -> impl Iterator<Item = u8> + '_ {
        name.bytes().map(|byte| match byte {
            b' ' | b'_' | b'.' => b'-',
            byte => byte.to_ascii_lowercase(),
        })
    }
    folded(a).eq(folded(b))
}

/// The model `name` stands for, among all hosted models or those of one
/// `provider`, with the provider that a name alone selects. An API key and a
/// subscription reach the same models of a vendor.
fn named_model(
    provider: Option<&str>,
    name: &str,
) -> Option<(&'static ProviderId, &'static NamedModel)> {
    // The older `claude-code-<model>` names mean the same models.
    let name = normalize_model_id(name).replacen("claude-code-", "claude-", 1);
    NAMED_MODELS
        .iter()
        .filter(|(owner, _)| match provider {
            None => true,
            Some("anthropic") => *owner == ProviderId::ClaudeCode,
            Some("openai-chatgpt") => *owner == ProviderId::OpenAiCodex,
            Some("openai") => matches!(owner, ProviderId::OpenAi | ProviderId::OpenAiCodex),
            Some(provider) => owner.as_str() == provider,
        })
        .flat_map(|(owner, models)| models.iter().map(move |model| (owner, model)))
        .find(|(owner, model)| {
            let aliases: &[&str] = match (owner, provider) {
                // What the Codex plan retired, OpenAI may still serve.
                (ProviderId::OpenAiCodex, Some("openai" | "openai-chatgpt")) => &[],
                _ => model.aliases,
            };
            same_name(model.id, &name) || aliases.iter().any(|alias| same_name(alias, &name))
        })
}

/// The models a client offers in a picker. (Availability still depends on the
/// provider's credential; this is the menu, not a guarantee.)
///
/// An entry's `id` is what [`resolve_model_selection`] returns for it, which
/// `GET /v1/models` reports as `current.model`: ACP clients match the selected
/// mode against this list, so the two must not differ even in case. Select
/// Antigravity by its qualified route, because Cursor also uses the id `auto`.
/// The keyless `fake*` models and the `openai-compatible` catch-all never
/// appear here.
pub fn known_models() -> Vec<KnownModel> {
    let mut models: Vec<KnownModel> = NAMED_MODELS
        .iter()
        .flat_map(|(provider, models)| {
            models.iter().filter_map(|model| {
                Some(KnownModel {
                    id: model.id.into(),
                    provider: provider.as_str().into(),
                    label: model.label?.into(),
                })
            })
        })
        .collect();
    // Models the Codex CLI's own catalog knows about join the Codex menu after
    // the named ones. Only ids the resolver routes back to the same id are
    // advertised (see `known_models_id_equals_resolved_model`).
    let extras: Vec<KnownModel> = discovered_codex_models()
        .iter()
        .filter(|found| {
            !models
                .iter()
                .any(|model| model.provider == "openai-codex" && model.id == found.slug)
                && resolve_model_selection(&ProviderEnv {
                    vars: BTreeMap::from([("OCEAN_MODEL".to_string(), found.slug.clone())]),
                    ..ProviderEnv::default()
                })
                .is_ok_and(|sel| sel.provider == ProviderId::OpenAiCodex && sel.model == found.slug)
        })
        .map(|found| KnownModel {
            label: model_display_label(&found.display_name).to_owned(),
            id: found.slug.clone(),
            provider: "openai-codex".to_string(),
        })
        .collect();
    if !extras.is_empty() {
        let at = models
            .iter()
            .rposition(|model| model.provider == "openai-codex")
            .map_or(models.len(), |i| i + 1);
        models.splice(at..at, extras);
    }
    models
}

const MAX_DISCOVERED_CODEX_MODELS: usize = 50;
const MAX_CODEX_CACHE_BYTES: u64 = 4 * 1024 * 1024;

/// A model read from the Codex CLI's `models_cache.json`.
#[derive(Debug, Clone)]
struct DiscoveredCodexModel {
    slug: String,
    display_name: String,
    context: Option<u32>,
    /// `None` when the entry lists no usable efforts.
    efforts: Option<&'static [&'static str]>,
}

#[cfg(test)]
thread_local! {
    /// How many times this thread parsed a Codex catalog file.
    static CODEX_CACHE_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// Per-thread stand-in for `CODEX_HOME` so tests never mutate process env.
    static TEST_CODEX_HOME: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// `$CODEX_HOME/models_cache.json`, else `.codex/models_cache.json` under the
/// selected home directory.
fn codex_models_cache_path() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(dir) = TEST_CODEX_HOME.with(|cell| cell.borrow().clone()) {
        return Some(dir.join("models_cache.json"));
    }
    if let Some(dir) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir).join("models_cache.json"));
    }
    home_dir_with(
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("USERPROFILE").as_deref(),
    )
    .map(|home| home.join(".codex/models_cache.json"))
}

/// Intern an effort list so discovered lists can be handed out as `'static`.
fn intern_efforts(levels: Vec<&'static str>) -> &'static [&'static str] {
    use std::sync::{Mutex, OnceLock};
    static POOL: OnceLock<Mutex<Vec<&'static [&'static str]>>> = OnceLock::new();
    let mut pool = POOL
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(found) = pool.iter().find(|known| **known == levels.as_slice()) {
        return found;
    }
    // At most one leak per distinct list, drawn from 7 fixed names.
    let leaked: &'static [&'static str] = Box::leak(levels.into_boxed_slice());
    pool.push(leaked);
    leaked
}

/// How long one parse of the Codex catalog is trusted while the file's size
/// and modification time stay the same. A rewrite to the same size within one
/// coarse timestamp tick looks unchanged; this bounds how long it can go unseen.
const CODEX_CATALOG_REUSE_FOR: std::time::Duration = std::time::Duration::from_secs(10);

/// The Codex CLI catalog, parsed again when the file changes (its path, size
/// or modification time) or the last parse is older than
/// [`CODEX_CATALOG_REUSE_FOR`]. Catalog lookups ask for it once per known
/// model (`model_routes` → `model_effort_levels`), and `models_cache.json`
/// runs to hundreds of kilobytes: parsed per call, one `GET /v1/models` parsed
/// it thousands of times and took over 20 seconds of CPU.
fn discovered_codex_models() -> std::sync::Arc<Vec<DiscoveredCodexModel>> {
    type Stamp = Option<(u64, Option<std::time::SystemTime>)>;
    type Parsed = BTreeMap<
        PathBuf,
        (
            Stamp,
            std::time::Instant,
            std::sync::Arc<Vec<DiscoveredCodexModel>>,
        ),
    >;
    static PARSED: std::sync::Mutex<Parsed> = std::sync::Mutex::new(BTreeMap::new());
    let Some(path) = codex_models_cache_path() else {
        return std::sync::Arc::default();
    };
    let stamp: Stamp = std::fs::metadata(&path)
        .ok()
        .map(|meta| (meta.len(), meta.modified().ok()));
    let mut parsed = PARSED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((parsed_stamp, parsed_at, models)) = parsed.get(&path) {
        if *parsed_stamp == stamp && parsed_at.elapsed() < CODEX_CATALOG_REUSE_FOR {
            return models.clone();
        }
    }
    let models = std::sync::Arc::new(parse_codex_models(&path));
    parsed.insert(path, (stamp, std::time::Instant::now(), models.clone()));
    models
}

/// Read-only, best-effort parse of the Codex CLI catalog. Any failure yields an
/// empty list; nothing is logged above debug level.
fn parse_codex_models(path: &Path) -> Vec<DiscoveredCodexModel> {
    #[cfg(test)]
    CODEX_CACHE_PARSES.with(|parses| parses.set(parses.get() + 1));
    let read = || -> Option<serde_json::Value> {
        let file = std::fs::File::open(path).ok()?;
        if file.metadata().ok()?.len() > MAX_CODEX_CACHE_BYTES {
            return None;
        }
        serde_json::from_reader(std::io::BufReader::new(file)).ok()
    };
    // A missing, unreadable or malformed cache is normal; stay silent.
    let Some(root) = read() else {
        return Vec::new();
    };
    let mut out: Vec<DiscoveredCodexModel> = Vec::new();
    for entry in root
        .get("models")
        .and_then(|m| m.as_array())
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        if out.len() >= MAX_DISCOVERED_CODEX_MODELS {
            break;
        }
        let Some(slug) = entry.get("slug").and_then(|v| v.as_str()) else {
            continue;
        };
        if slug.is_empty()
            || slug.len() > 64
            || slug.contains('/')
            || slug.chars().any(char::is_whitespace)
            || normalize_model_id(slug) != slug
            || out.iter().any(|seen| seen.slug == slug)
        {
            continue;
        }
        let display_name = entry
            .get("display_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|name| !name.is_empty() && name.len() <= 128)
            .unwrap_or(slug)
            .to_string();
        let context = entry
            .get("context_window")
            .and_then(|v| v.as_u64())
            .filter(|n| *n > 0)
            .and_then(|n| u32::try_from(n).ok());
        let efforts = entry
            .get("supported_reasoning_levels")
            .and_then(|v| v.as_array())
            .map(|levels| {
                let supported: Vec<&str> = levels
                    .iter()
                    .filter_map(|level| level["effort"].as_str().or(level.as_str()))
                    .collect();
                encoder_effort_levels(slug)
                    .iter()
                    .copied()
                    .filter(|level| supported.contains(level))
                    .collect::<Vec<_>>()
            })
            .filter(|kept| !kept.is_empty())
            .map(intern_efforts);
        out.push(DiscoveredCodexModel {
            slug: slug.to_string(),
            display_name,
            context,
            efforts,
        });
    }
    out
}

/// A discovered Codex model that this build does not know by name.
fn discovered_codex_model(id: &str) -> Option<DiscoveredCodexModel> {
    if named_model(Some("openai-codex"), id).is_some() {
        return None;
    }
    discovered_codex_models()
        .iter()
        .find(|found| found.slug == id)
        .cloned()
}

/// A known model plus whether its provider credential is actually present in
/// the given environment — the difference between "the menu" and "what the
/// kitchen can cook". `credential_source` names where the credential came from
/// (env var / auth file) when present, so a picker can show it. Serialized
/// flat: `id`/`provider`/`label` stay top-level, keeping `GET /v1/models`
/// backward compatible (readiness is purely additive).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadyModel {
    #[serde(flatten)]
    pub model: KnownModel,
    pub ready: bool,
    #[serde(default)]
    pub effort_levels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_source: Option<CredentialSource>,
    #[serde(flatten)]
    pub unready: UnreadyDetails,
}

/// Effort choices supported by Ocean's current wire encoder for this model.
/// This is additive catalog metadata; older clients can ignore it.
///
/// A level is listed only when choosing it changes the request: levels the
/// encoder folds into another level are left out, and a route whose encoder
/// sends no effort parameter gets an empty list, which clients render as no
/// effort control. `off` appears only where the encoder can turn thinking off.
pub fn model_effort_levels(id: &str) -> &'static [&'static str] {
    discovered_codex_model(id)
        .and_then(|found| found.efforts)
        .unwrap_or_else(|| encoder_effort_levels(id))
}

/// The efforts a request can state for a model, before the Codex CLI's catalog
/// narrows them down. Like the encoders, this lists the older models and takes
/// an id it does not know for a newer one.
fn encoder_effort_levels(id: &str) -> &'static [&'static str] {
    // Grok has one list for the xAI API and the Grok CLI.
    match id.strip_prefix("xai/").unwrap_or(id) {
        // No effort parameter is sent on these routes.
        "auto" | "grok-4.7-build-fast" | "kimi-for-coding-highspeed" => &[],
        id if id.starts_with("kimi-k2") || id.starts_with("gpt-4") => &[],
        "grok-4.7" | "grok-4.6" => &["low", "medium", "high", "xhigh"],
        "grok-4.5" => &["low", "medium", "high"],
        "grok-4.3" => &["off", "low", "medium"],
        // The GPT and Claude models that can stop thinking.
        "gpt-6.1-terra" | "gpt-6-sol" | "gpt-6-luna" | "claude-sonnet-5-5" | "claude-haiku-5-5"
        | "claude-sonnet-5" | "claude-opus-4-8" | "claude-opus-4-7" => {
            &["off", "low", "medium", "high", "xhigh", "max"]
        }
        id if id.starts_with("gpt-5.6") => &["off", "low", "medium", "high", "xhigh", "max"],
        "gpt-5.1" => &["off", "low", "medium", "high"],
        id if id.starts_with("gpt-5.3") => &["low", "medium", "high", "xhigh"],
        id if id.starts_with("gpt-5") => &["off", "low", "medium", "high", "xhigh"],
        // These take a thinking budget instead of an effort.
        "claude-haiku-4-5" | "claude-sonnet-4-6" => {
            &["off", "minimal", "low", "medium", "high", "xhigh"]
        }
        id if id.starts_with("deepseek-") => &["off", "low", "high", "max"],
        "MiniMax-M3" | "glm-5.1" | "glm-5-turbo" | "glm-5" => &["off"],
        id if id.starts_with("glm-4") => &["off"],
        "glm-5.2" => &["off", "high", "max"],
        "kimi-for-coding" => &["low", "high", "max"],
        id if ["glm-", "kimi-k3", "k3"]
            .iter()
            .any(|family| id.starts_with(family)) =>
        {
            &["low", "high", "max"]
        }
        "gemini-helium" => &["minimal", "low", "medium", "high", "xhigh"],
        "gemini-3.6-flash" => &["minimal", "low", "medium", "high"],
        "gemini-4-neon" | "gemini-4-hydrogen" => &["low", "medium", "high", "xhigh"],
        id if id.starts_with("gemini-") => &["low", "medium", "high"],
        _ => &["low", "medium", "high", "xhigh", "max"],
    }
}

/// Whether a model on the Chat Completions wire takes pictures. The answer is
/// no unless its provider says so: a model that takes none refuses every later
/// request of a chat that holds a picture. What a local server's model takes is
/// asked at the server.
pub fn model_takes_images(provider: &ProviderId, id: &str) -> bool {
    match provider {
        ProviderId::MiniMax | ProviderId::OpenAi | ProviderId::Xai => true,
        ProviderId::DeepSeek => id == "deepseek-flash",
        ProviderId::Glm => id == "glm-5.4" || id == "glm-5.3-flash",
        ProviderId::Kimi => id.starts_with("kimi-k3"),
        _ => false,
    }
}

/// Per-model readiness for `GET /v1/models`: resolve each distinct provider's
/// credential once (env vars → Ocean auth file → Codex CLI fallback — the same
/// chain a real turn's selection uses) and stamp every model of that provider.
/// A resolver error (unreadable auth file, unroutable alias) marks the
/// provider not-ready rather than failing the listing.
///
/// Readiness is CONFIGURATION truth, not a liveness probe: a ready provider
/// can still 429/5xx at call time. It answers "could a turn select this model
/// right now", which is what a model picker needs.
pub fn known_models_with_readiness(env: &ProviderEnv) -> Vec<ReadyModel> {
    let mut rows = configured_models(env);
    RefusalProjection::for_env(env).apply_catalog(env, &mut rows, &mut []);
    rows
}

pub fn configured_models(env: &ProviderEnv) -> Vec<ReadyModel> {
    let mut by_provider = BTreeMap::new();
    known_models()
        .into_iter()
        .chain(XAI_MODELS.map(|(id, label)| KnownModel {
            id: format!("xai/{id}"),
            provider: "xai".into(),
            label: label.into(),
        }))
        .map(|m| {
            let (ready, credential_source, unready) = by_provider
                .entry(m.provider.clone())
                .or_insert_with(|| {
                    let mut probe = env.clone();
                    probe.vars.remove("OCEAN_PROVIDER");
                    let spec = if m.provider == "antigravity" {
                        format!("{}/{}", m.provider, m.id)
                    } else {
                        m.id.clone()
                    };
                    provider_ready(&probe, &spec)
                })
                .clone();
            ReadyModel {
                effort_levels: model_effort_levels(&m.id)
                    .iter()
                    .map(|level| (*level).into())
                    .collect(),
                model: m,
                ready,
                credential_source,
                unready,
            }
        })
        .collect()
}

/// Additive picker entries with an unambiguous provider-qualified selection id.
/// Legacy `KnownModel.id` stays equal to the provider wire model id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelRoute {
    pub id: String,
    pub model_id: String,
    pub provider: String,
    pub label: String,
    pub ready: bool,
    pub effort_levels: Vec<String>,
    pub aliases: Vec<String>,
    #[serde(flatten)]
    pub unready: UnreadyDetails,
}

/// Presentation metadata only. Every tier remains selectable by exact route id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelTier {
    Featured,
    Standard,
    Legacy,
    Internal,
}

impl ModelRoute {
    /// Use the provider and wire id so discovery, labels and auth readiness
    /// cannot change a model's tier or classify a same-named local model.
    pub fn tier(&self) -> ModelTier {
        use ModelTier::*;
        match (self.provider.as_str(), self.model_id.as_str()) {
            ("openai-codex" | "openai" | "openai-chatgpt", "codex-auto-review" | "gpt-reserve") => {
                Internal
            }
            ("openai-codex" | "openai" | "openai-chatgpt", id)
                if id.starts_with("gpt-5") || id.starts_with("gpt-4") =>
            {
                Legacy
            }
            ("glm", id)
                if id.starts_with("glm-4.")
                    || matches!(id, "glm-5" | "glm-5-turbo" | "glm-5.1" | "glm-5.2") =>
            {
                Legacy
            }
            ("kimi" | "kimi-coding", id) if id.starts_with("kimi-k2") => Legacy,
            ("kimi-coding", "kimi-for-coding" | "kimi-for-coding-highspeed") => Legacy,
            ("kimi-coding", id) if id.starts_with("k2") => Legacy,

            ("openai-codex" | "openai" | "openai-chatgpt", "gpt-6.3-astra" | "gpt-6.2-sol")
            | ("openai-chatgpt", "gpt-6.1-sol" | "gpt-6.1-terra")
            | (
                "claude-code" | "anthropic",
                "claude-fable-5-2" | "claude-opus-5-6" | "claude-sonnet-5-6",
            )
            | ("google", "gemini-4-neon" | "gemini-4-hydrogen")
            | ("glm", "glm-5.4")
            | ("kimi", "kimi-k3.1-pro")
            | ("kimi-coding", "k3.1-pro")
            | ("minimax", "MiniMax-M4" | "MiniMax-M3.1-Flash")
            | ("deepseek", "deepseek-v4-pro" | "deepseek-flash")
            | ("grok" | "xai", "grok-4.7")
            | ("cursor" | "antigravity", "auto") => Featured,
            _ => Standard,
        }
    }
}

/// Pure catalog; readiness is resolved separately from the caller's environment.
pub fn model_routes() -> Vec<ModelRoute> {
    let route = |provider: &str, model_id: &str, label: &str, aliases: Vec<String>| ModelRoute {
        id: format!("{provider}/{model_id}"),
        model_id: model_id.into(),
        provider: provider.into(),
        label: label.into(),
        ready: false,
        unready: Default::default(),
        effort_levels: model_effort_levels(model_id)
            .iter()
            .map(|level| (*level).into())
            .collect(),
        aliases,
    };
    let menu = known_models();
    let mut routes = Vec::new();
    for model in &menu {
        let provider = &model.provider;
        let names =
            named_model(Some(provider), &model.id).map_or(&[][..], |(_, named)| named.aliases);
        let mut aliases: Vec<String> = names
            .iter()
            .flat_map(|name| [name.to_string(), format!("{provider}/{name}")])
            .collect();
        // A bare `auto` is Cursor's.
        if provider != "antigravity" {
            aliases.push(model.id.clone());
        }
        routes.push(route(provider, &model.id, &model.label, aliases));
    }
    for model in &menu {
        // The reserve and review models exist on a Codex plan only.
        let api_provider = if model.provider == "openai-codex"
            && openai_uses_responses(&model.id)
            && !matches!(model.id.as_str(), "gpt-reserve" | "codex-auto-review")
        {
            "openai"
        } else if model.provider == "claude-code" {
            "anthropic"
        } else {
            continue;
        };
        routes.push(route(api_provider, &model.id, &model.label, Vec::new()));
    }
    for (model_id, label) in XAI_MODELS {
        routes.push(route("xai", model_id, label, Vec::new()));
    }
    // ChatGPT-plan choices must stay qualified: the same GPT ids also route
    // through Codex and the metered OpenAI API, so adding them to `known_models`
    // would make its bare-id contract ambiguous.
    for (model_id, label) in [
        ("gpt-6.1-sol", "GPT-6.1 Sol"),
        ("gpt-6.1-terra", "GPT-6.1 Terra"),
        ("gpt-6-sol", "GPT-6 Sol"),
        ("gpt-6-luna", "GPT-6 Luna"),
        ("gpt-6-astra", "GPT-6 Astra"),
    ] {
        routes.push(route("openai-chatgpt", model_id, label, Vec::new()));
    }
    routes
}

/// Catalog-only membership check for bare and qualified selection ids, on the
/// menu or not. Returns the durable wire-model/provider pair without accessing
/// credentials.
pub fn catalog_model(spec: &str) -> Option<KnownModel> {
    model_routes()
        .into_iter()
        .find(|route| route.id == spec || route.aliases.iter().any(|alias| alias == spec))
        .map(|route| KnownModel {
            id: route.model_id,
            provider: route.provider,
            label: route.label,
        })
        .or_else(|| named_catalog_model(spec))
        .or_else(|| chatgpt_account_model(spec))
        .or_else(|| antigravity_catalog_model(spec))
        .or_else(|| mesh_catalog_model(spec))
        .or_else(|| {
            let (provider, name) =
                qualified_local_model(spec).filter(|(_, name)| local_model_name(name))?;
            Some(KnownModel {
                id: name.into(),
                provider: provider.into(),
                label: name.into(),
            })
        })
}

/// A model known by name that no menu route carries: one that is off the menu,
/// or a name spelled another way. A qualified name keeps its provider.
fn named_catalog_model(spec: &str) -> Option<KnownModel> {
    let (provider, name) = match spec.split_once('/') {
        Some((provider, name)) => (Some(provider), name),
        None => (None, spec),
    };
    let (owner, model) = named_model(provider, name)?;
    Some(KnownModel {
        id: model.id.into(),
        provider: provider.unwrap_or(owner.as_str()).into(),
        label: model.label.unwrap_or(model.id).into(),
    })
}

/// A qualified `antigravity/<id>` route that `agy models` listed. Antigravity
/// ids are discovered per signed-in account and passed to `agy` verbatim (see
/// `resolve_model_selection`), so like the ChatGPT plan only the shape is
/// checked here; without this a session pinned on a listed Gemini model is
/// refused at creation.
fn antigravity_catalog_model(spec: &str) -> Option<KnownModel> {
    let id = spec.strip_prefix("antigravity/")?;
    let valid = !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    valid.then(|| KnownModel {
        id: id.to_string(),
        provider: ProviderId::Antigravity.as_str().into(),
        label: id.to_string(),
    })
}

/// A qualified `mesh/<model>@<peer>` route, so a session pin on a mesh model
/// keeps its peer. Only the shape is checked here; whether the peer is in
/// `OCEAN_MESH_PEERS` is decided when the selection resolves.
fn mesh_catalog_model(spec: &str) -> Option<KnownModel> {
    let id = spec.strip_prefix("mesh/")?;
    let (model, peer) = id.rsplit_once('@')?;
    (local_model_name(model) && mesh_peer_name(peer)).then(|| KnownModel {
        id: id.to_string(),
        provider: ProviderId::Mesh.as_str().into(),
        label: local_model_label(model, peer),
    })
}

/// ChatGPT-plan exposes an account-scoped catalog, so newly listed slugs
/// cannot be bundled into this binary's static catalog. A qualified
/// `openai-chatgpt/<slug>` route is still an explicit catalog selection: session
/// pins and route reconstruction must keep it on the ChatGPT-plan provider
/// instead of degrading to a bare id that routes through Codex or the API key.
fn chatgpt_account_model(spec: &str) -> Option<KnownModel> {
    let model = spec.strip_prefix("openai-chatgpt/")?;
    let valid = !model.is_empty()
        && model
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    valid.then(|| KnownModel {
        id: model.to_string(),
        provider: "openai-chatgpt".into(),
        label: model.to_string(),
    })
}

pub fn model_routes_with_readiness(env: &ProviderEnv) -> Vec<ModelRoute> {
    let mut rows = configured_routes(env);
    RefusalProjection::for_env(env).apply_catalog(env, &mut [], &mut rows);
    rows
}

pub fn configured_routes(env: &ProviderEnv) -> Vec<ModelRoute> {
    let mut readiness = BTreeMap::new();
    model_routes()
        .into_iter()
        .chain(local_model_routes(env))
        .map(|mut route| {
            let (ready, _, unready) = readiness
                .entry(route.provider.clone())
                .or_insert_with(|| provider_ready(env, &route.id));
            route.ready = *ready;
            route.unready = *unready;
            route
        })
        .collect()
}

/// Resolve model selection without reading credential values.
pub fn resolve_model_selection(env: &ProviderEnv) -> Result<ModelSelection, ProviderConfigError> {
    // No hardcoded model. The operator's choice flows in as OCEAN_MODEL (set
    // explicitly, or injected from the persisted last-used selection). A cold
    // machine with no choice anywhere may set OCEAN_DEFAULT_MODEL in its env —
    // still config, never code. If nothing is selected, we error rather than
    // silently pick one for you.
    let chosen = env
        .get("OCEAN_MODEL")
        .or_else(|| env.get("OCEAN_DEFAULT_MODEL"))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(chosen) = chosen else {
        return Err(ProviderConfigError::NoModelSelected);
    };
    // Ahead of mesh routes, because a local server's own ids may contain `@`.
    if let Some((provider, model)) = qualified_local_model(chosen) {
        return model_for_explicit_provider(provider, model, env);
    }
    // A model on a mesh peer, as `mesh/<model>@<peer>` or `<model>@<peer>`.
    // The selection keeps the peer in its model id; see `mesh_wire_model`.
    if let Some((peer, model)) = mesh_selection(env, chosen) {
        if !local_model_name(model) {
            return Err(ProviderConfigError::UnknownModel {
                model: chosen.to_string(),
            });
        }
        let id = format!("{model}@{}", peer.name);
        let (context_window, max_output_tokens) = model_limits(env, &ProviderId::Mesh, &id);
        return Ok(ModelSelection {
            provider: ProviderId::Mesh,
            model: id,
            base_url: peer.base_url,
            context_window,
            max_output_tokens,
        });
    }
    if chosen.starts_with("mesh/") {
        // No configured peer by that name (see OCEAN_MESH_PEERS).
        return Err(ProviderConfigError::MissingBaseUrl {
            provider: ProviderId::Mesh.as_str().to_string(),
        });
    }
    // A qualified route outranks an ambient provider pin, which outranks the
    // provider that a bare name belongs to.
    let (provider, model) = match chosen.split_once('/') {
        Some((provider, model)) => (Some(provider), model),
        None => (env.setting("OCEAN_PROVIDER"), chosen),
    };
    if let Some(provider) = provider {
        return model_for_explicit_provider(&provider.to_ascii_lowercase(), model, env);
    }
    if let Some((provider, named)) = named_model(None, model) {
        return model_for_explicit_provider(provider.as_str(), named.id, env);
    }
    match normalize_model_id(model).as_str() {
        // Keyless test models: `fake-tool` makes one tool call and
        // `fake-surface` one `surface_patch` call through the real agent loop.
        "fake" => model_for_explicit_provider("fake", "fake-ok", env),
        fake @ ("fake-ok" | "fake-tool" | "fake-surface") => {
            model_for_explicit_provider("fake", fake, env)
        }
        _ if env.setting("OCEAN_OPENAI_BASE_URL").is_some() => {
            model_for_explicit_provider(OPENAI_COMPATIBLE, model, env)
        }
        slug if discovered_codex_model(slug).is_some() => {
            model_for_explicit_provider("openai-codex", slug, env)
        }
        _ => Err(ProviderConfigError::UnknownModel {
            model: model.to_string(),
        }),
    }
}

/// Overrides the Codex subscription endpoint (`chatgpt.com/backend-api/codex`)
/// with another server: a local stand-in when testing account failover, or a
/// proxy. Unset in production.
pub const ENV_CODEX_BASE_URL: &str = "OCEAN_CODEX_BASE_URL";

fn normalize_model_id(model: &str) -> String {
    model
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|ch| if ch == ' ' || ch == '_' { '-' } else { ch })
        .collect()
}

/// Whether OpenAI gets a model's requests on the Responses API: GPT-5 and
/// later. Chat Completions refuses tools to these models while they reason, so
/// only the GPT-4 family and fine-tunes are left on it.
pub fn openai_uses_responses(model: &str) -> bool {
    let generation = model
        .strip_prefix("gpt-")
        .and_then(|rest| rest.split(['.', '-']).next()?.parse::<u32>().ok());
    generation.is_some_and(|generation| generation >= 5)
        || matches!(model, "gpt-reserve" | "codex-auto-review")
}

/// Explicit context for an exact provider-qualified local or compatible route.
pub fn configured_local_context_window(
    env: &ProviderEnv,
    provider: &str,
    model: &str,
    max_output_tokens: u32,
) -> Option<u32> {
    if !matches!(
        provider,
        "ollama" | "llama-cpp" | "openai-compatible" | "mesh"
    ) {
        return None;
    }
    let windows: serde_json::Value =
        serde_json::from_str(env.get("OCEAN_LOCAL_CONTEXT_WINDOWS")?).ok()?;
    windows
        .get(format!("{provider}/{model}"))
        .and_then(serde_json::Value::as_u64)
        .and_then(|window| u32::try_from(window).ok())
        .filter(|window| *window > max_output_tokens)
}

/// Whether an exact provider-qualified local or compatible route takes images,
/// from `OCEAN_LOCAL_VISION`. Anything but a JSON boolean leaves it to what the
/// backend reports.
pub fn configured_local_vision(env: &ProviderEnv, provider: &str, model: &str) -> Option<bool> {
    if !matches!(
        provider,
        "ollama" | "llama-cpp" | "openai-compatible" | "mesh"
    ) {
        return None;
    }
    let vision: serde_json::Value = serde_json::from_str(env.get("OCEAN_LOCAL_VISION")?).ok()?;
    vision.get(format!("{provider}/{model}"))?.as_bool()
}

/// Resolve `model` on `provider`. An id that Ocean does not know by name is sent
/// as written.
fn model_for_explicit_provider(
    provider: &str,
    model: &str,
    env: &ProviderEnv,
) -> Result<ModelSelection, ProviderConfigError> {
    let unknown = || ProviderConfigError::UnknownModel {
        model: format!("{provider}/{model}"),
    };
    let url = |name: &str, default: &'static str| env.setting(name).unwrap_or(default);
    let (id, base_url) = match provider {
        "deepseek" => (ProviderId::DeepSeek, DEEPSEEK_BASE_URL),
        "openai" => (ProviderId::OpenAi, OPENAI_BASE_URL),
        "openai-chatgpt" => (ProviderId::OpenAiChatGpt, OPENAI_BASE_URL),
        "openai-codex" | "codex" => (
            ProviderId::OpenAiCodex,
            url(ENV_CODEX_BASE_URL, CODEX_BASE_URL),
        ),
        "anthropic" => (ProviderId::Anthropic, ANTHROPIC_BASE_URL),
        "claude-code" => (ProviderId::ClaudeCode, ANTHROPIC_BASE_URL),
        "minimax" => (
            ProviderId::MiniMax,
            url("OCEAN_MINIMAX_BASE_URL", MINIMAX_BASE_URL),
        ),
        "kimi-coding" => (
            ProviderId::KimiCoding,
            url("OCEAN_KIMI_CODING_BASE_URL", KIMI_CODING_BASE_URL),
        ),
        "kimi" | "moonshot" => (ProviderId::Kimi, MOONSHOT_BASE_URL),
        "glm" | "zhipu" | "zhipuai" => (ProviderId::Glm, url("OCEAN_GLM_BASE_URL", GLM_BASE_URL)),
        "google" | "gemini" => (ProviderId::Google, GOOGLE_BASE_URL),
        "xai" => (ProviderId::Xai, url("OCEAN_XAI_BASE_URL", XAI_BASE_URL)),
        "grok" => (ProviderId::Grok, "native-cli://grok"),
        "cursor" => (ProviderId::Cursor, "native-cli://cursor"),
        "antigravity" => (ProviderId::Antigravity, "native-cli://antigravity"),
        "fake" => (ProviderId::Fake, "fake://local"),
        OPENAI_COMPATIBLE => (
            ProviderId::OpenAiCompatible,
            env.setting("OCEAN_OPENAI_BASE_URL").ok_or_else(|| {
                ProviderConfigError::MissingBaseUrl {
                    provider: provider.into(),
                }
            })?,
        ),
        _ => {
            let (id, _, url_var, default_url) = LOCAL_PROVIDERS
                .into_iter()
                .find(|(id, _, _, _)| id.as_str() == provider)
                .ok_or_else(unknown)?;
            (id, url(url_var, default_url))
        }
    };
    let known = match id {
        ProviderId::Xai => XAI_MODELS
            .iter()
            .map(|(id, _)| *id)
            .find(|id| same_name(id, model)),
        _ => named_model(Some(id.as_str()), model).map(|(_, named)| named.id),
    };
    let valid = match id {
        // xAI's list is complete, and Kimi Code answers an id that it does not
        // know with an older model instead of an error.
        ProviderId::Xai | ProviderId::KimiCoding => known.is_some(),
        ProviderId::OpenAiCompatible | ProviderId::Ollama | ProviderId::LlamaCpp => {
            local_model_name(model)
        }
        _ => known.is_some() || (local_model_name(model) && !model.contains('/')),
    };
    if !valid {
        return Err(unknown());
    }
    let model = known.unwrap_or(model);
    let (context_window, max_output_tokens) = model_limits(env, &id, model);
    Ok(ModelSelection {
        provider: id,
        model: model.into(),
        base_url: base_url.into(),
        context_window,
        max_output_tokens,
    })
}

/// The context window of a model, and the room the agent loop keeps free for its
/// reply. That room is the length a provider grants when a request names none,
/// not its ceiling: DeepSeek allows 393,216 tokens, and keeping that free would
/// give up 38% of the window for replies that never come. Kimi K2.6 and GLM 4.5
/// have no published length, so their 32,768 is Ocean's own number.
fn model_limits(env: &ProviderEnv, provider: &ProviderId, id: &str) -> (u32, u32) {
    use ProviderId::*;
    let (window, reply) = match (provider, id) {
        (DeepSeek, _) => (1_000_000, 65_536),
        (OpenAi, id) if !openai_uses_responses(id) => (128_000, 16_384),
        (
            OpenAi | OpenAiChatGpt,
            "gpt-5.4-mini" | "gpt-5.4-nano" | "gpt-5.3-codex" | "gpt-5.2" | "gpt-5.1",
        ) => (400_000, 128_000),
        (OpenAi | OpenAiChatGpt, _) => (1_050_000, 128_000),
        // Codex gives a plan smaller windows than the same models have on the API.
        (OpenAiCodex, "gpt-6.2-sol" | "gpt-6.1-sol" | "gpt-6.1-terra") => (500_000, 128_000),
        (OpenAiCodex, id) => (
            discovered_codex_model(id)
                .and_then(|found| found.context)
                .unwrap_or(272_000),
            128_000,
        ),
        (Anthropic | ClaudeCode, "claude-haiku-4-5") => (200_000, 64_000),
        (Anthropic | ClaudeCode, _) => (1_000_000, 128_000),
        (MiniMax, "MiniMax-M3") => (1_000_000, 65_536),
        (MiniMax, _) => (1_000_000, 131_072),
        (KimiCoding, "k3-256k" | "kimi-for-coding-highspeed") => (262_144, 131_072),
        (KimiCoding, _) => (1_048_576, 131_072),
        (Kimi, id) if id.starts_with("kimi-k2") => (262_144, 32_768),
        (Kimi, _) => (1_048_576, 131_072),
        (Glm, "glm-5.4" | "glm-5.3" | "glm-5.3-flash" | "glm-5.2") => (1_000_000, 65_536),
        (Glm, id) if id.starts_with("glm-4.5") => (128_000, 32_768),
        (Glm, _) => (200_000, 65_536),
        (Google, _) => (1_048_576, 65_536),
        (Xai, "grok-4.3") => (1_000_000, 128_000),
        (Xai, _) => (500_000, 128_000),
        (Grok | Cursor, _) => (200_000, 16_384),
        (Antigravity, _) => (1_000_000, 65_536),
        (OpenAiCompatible, _) => (128_000, 16_384),
        (Ollama | LlamaCpp | Mesh, _) => (16_384, 2_048),
        (Fake, _) => (1_000, 1_000),
    };
    // The operator knows what a local server was started with.
    let window =
        configured_local_context_window(env, provider.as_str(), id, reply).unwrap_or(window);
    (window, reply)
}

fn resolve_credential(
    env: &ProviderEnv,
    provider: &ProviderId,
) -> Result<Option<ResolvedCredential>, ProviderConfigError> {
    if !provider.requires_credential() {
        return Ok(None);
    }

    // Codex auth has its own resolution chain (valid Ocean `openai-codex` OAuth
    // block, else Codex CLI auth JSON) that also keeps the account id in sync,
    // so delegate to the dedicated helper.
    if matches!(provider, ProviderId::OpenAiCodex) {
        return Ok(resolve_codex_auth(env)?.map(|auth| ResolvedCredential {
            secret: SecretString::new(auth.access_token)
                .expect("resolve_codex_auth only yields non-empty tokens"),
            source: auth.source,
            kind: CredentialKind::OAuthBearer,
        }));
    }
    if matches!(provider, ProviderId::OpenAiChatGpt) {
        if let Some(path) = env.auth_file.as_ref().filter(|path| path.exists()) {
            let json = read_auth_json(path)?;
            if let Some(token) = oauth_access_token(&json, "openai-chatgpt") {
                return Ok(Some(ResolvedCredential {
                    secret: SecretString::new(token).expect("OAuth token is non-empty"),
                    source: CredentialSource::OceanAuthFile {
                        path: path.display().to_string(),
                    },
                    kind: CredentialKind::OAuthBearer,
                }));
            }
        }
        return Ok(None);
    }

    // 1. Plain API keys and provider-specific env credentials.
    for name in provider.credential_env_names() {
        let value = env.get(name);
        let value = if *provider == ProviderId::Xai {
            value.map(str::trim)
        } else {
            value
        };
        if let Some(secret) = value.and_then(SecretString::new) {
            let kind = if matches!(provider, ProviderId::ClaudeCode) {
                CredentialKind::OAuthBearer
            } else {
                CredentialKind::ApiKey
            };
            return Ok(Some(ResolvedCredential {
                secret,
                source: CredentialSource::Env {
                    name: (*name).into(),
                },
                kind,
            }));
        }
    }

    if let Some(path) = env.auth_file.as_ref().filter(|path| path.exists()) {
        let json = read_auth_json(path)?;
        let (token, kind) = if matches!(provider, ProviderId::ClaudeCode) {
            (
                oauth_access_token(&json, "claude-code")
                    .or_else(|| oauth_access_token(&json, "anthropic-oauth")),
                CredentialKind::OAuthBearer,
            )
        } else {
            (
                auth_file_key(&json, provider.as_str()),
                CredentialKind::ApiKey,
            )
        };
        if let Some(secret) = token.and_then(SecretString::new) {
            return Ok(Some(ResolvedCredential {
                secret,
                source: CredentialSource::OceanAuthFile {
                    path: path.display().to_string(),
                },
                kind,
            }));
        }
    }
    Ok(if matches!(provider, ProviderId::ClaudeCode) {
        native_claude::resolve(env)
    } else {
        None
    })
}

fn auth_file_key<'a>(json: &'a serde_json::Value, provider: &str) -> Option<&'a str> {
    json.pointer(&format!("/providers/{provider}/api_key"))
        .or_else(|| json.pointer(&format!("/{provider}/api_key")))
        .or_else(|| json.pointer(&format!("/{provider}/key")))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// Pull an OAuth access token from an auth.json block of `type: "oauth"`.
/// Used so the OpenAI provider can authenticate with the Codex OAuth login
/// (bearer token) when no plain api_key is configured.
fn oauth_access_token<'a>(json: &'a serde_json::Value, block: &str) -> Option<&'a str> {
    let entry = json.pointer(&format!("/{block}"))?;
    if entry.pointer("/type").and_then(serde_json::Value::as_str) != Some("oauth") {
        return None;
    }
    let token = entry
        .pointer("/access")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    // Reject expired blocks. `expires` is milliseconds since epoch when large,
    // seconds otherwise; a missing `expires` means "accept" (no expiry known).
    if let Some(expires) = entry
        .pointer("/expires")
        .and_then(serde_json::Value::as_i64)
    {
        let now_secs = unix_epoch_secs();
        let expires_secs = if expires >= 1_000_000_000_000 {
            expires / 1_000
        } else {
            expires
        };
        if expires_secs <= now_secs {
            return None;
        }
    }
    Some(token)
}

/// Current wall clock as Unix seconds, saturating to 0 if the clock is somehow
/// before the epoch (only on a badly misconfigured system).
fn unix_epoch_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Shared Ocean state/auth directory selection. Explicit Ocean and XDG paths
/// win; Windows also accepts USERPROFILE when HOME is absent or not absolute.
/// No filesystem access or cwd fallback occurs here. Consumers that historically
/// support a cwd fallback retain that decision themselves.
pub fn default_config_dir() -> Option<PathBuf> {
    config_dir_with(
        std::env::var_os("OCEAN_CONFIG_DIR").as_deref(),
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("USERPROFILE").as_deref(),
    )
}

fn config_dir_with(
    ocean: Option<&std::ffi::OsStr>,
    xdg: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    profile: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    ocean
        .map(PathBuf::from)
        .or_else(|| xdg.map(|path| PathBuf::from(path).join("ocean-rs")))
        .or_else(|| home_dir_with(home, profile).map(|path| path.join(".config/ocean-rs")))
}

/// [`default_config_dir`](fn@default_config_dir) over explicit values instead
/// of the process environment, in the same precedence order. Clients that
/// mirror the daemon's store in tests inject values through this rather than
/// mutating environment variables, which races unrelated readers in the same
/// test binary.
pub fn config_dir_from(
    ocean: Option<&std::ffi::OsStr>,
    xdg: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
    profile: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    config_dir_with(ocean, xdg, home, profile)
}

pub(crate) fn home_dir_with(
    home: Option<&std::ffi::OsStr>,
    profile: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        [home, profile]
            .into_iter()
            .flatten()
            .map(PathBuf::from)
            .find(|path| path.is_absolute())
    }
    #[cfg(not(windows))]
    {
        let _ = profile;
        home.map(PathBuf::from)
    }
}

fn default_ocean_auth_file() -> Option<PathBuf> {
    default_config_dir().map(|path| path.join("auth.json"))
}

/// Default Codex CLI auth file: `OCEAN_CODEX_AUTH_FILE` when set, otherwise
/// `.codex/auth.json` under the selected home directory (HOME, or Windows
/// USERPROFILE). Explicit Ocean path overrides retain precedence; the reader
/// checks existence without importing or writing the external credential file.
fn default_codex_auth_file() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("OCEAN_CODEX_AUTH_FILE") {
        return Some(PathBuf::from(path));
    }
    home_dir_with(
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("USERPROFILE").as_deref(),
    )
    .map(|home| home.join(".codex/auth.json"))
}

/// Read and parse an auth JSON file. Read/parse failures are surfaced as
/// [`ProviderConfigError::InvalidAuthFile`] so a malformed configured file is
/// visible rather than silently dropping credentials.
fn read_auth_json(path: &Path) -> Result<serde_json::Value, ProviderConfigError> {
    let text =
        std::fs::read_to_string(path).map_err(|err| ProviderConfigError::InvalidAuthFile {
            path: path.display().to_string(),
            message: err.to_string(),
        })?;
    serde_json::from_str(&text).map_err(|err| ProviderConfigError::InvalidAuthFile {
        path: path.display().to_string(),
        message: err.to_string(),
    })
}

fn base_url_host(base_url: &str) -> String {
    base_url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(base_url)
        .split('/')
        .next()
        .unwrap_or(base_url)
        .to_string()
}

#[cfg(test)]
mod local_model_tag_tests {
    use super::*;

    #[test]
    fn hugging_face_repo_requires_a_tagged_owner_and_repo() {
        assert_eq!(
            hugging_face_repo("hf.co/org/Repo-GGUF:Q4_K_M"),
            Some("Repo-GGUF")
        );
        for tag in [
            "org/Repo-GGUF:Q4_K_M",
            "hf.co/org/Repo-GGUF",
            "hf.co/org/sub/Repo-GGUF:Q4_K_M",
        ] {
            assert_eq!(hugging_face_repo(tag), None, "{tag}");
        }
    }

    #[test]
    fn registry_tag_distinguishes_hosts_from_namespaces() {
        for tag in ["ghcr.io/x", "localhost/x", "host:5000/x"] {
            assert!(registry_tag(tag), "{tag}");
        }
        assert!(!registry_tag("library/x"));
    }

    #[test]
    fn tag_name_strips_quantization_and_preserves_revisions() {
        assert_eq!(tag_name("qwen3:8b-q4_K_M"), "qwen3:8b");
        assert_eq!(tag_name("qwen3-8b:q4km"), "qwen3-8b");
        assert_eq!(tag_name("qwen3-8b-q4_k_m"), "qwen3-8b");
        assert_eq!(tag_name("qwen3-8b:instruct"), "qwen3-8b:instruct");
    }

    #[test]
    fn looks_like_quant_recognizes_mixed_case_quantizations() {
        assert!(looks_like_quant("q4_k_m"));
        assert!(looks_like_quant("Q8_0"));
        assert!(!looks_like_quant("instruct"));
    }

    #[test]
    fn same_base_url_ignores_whitespace_and_trailing_slashes() {
        let base = "http://localhost/v1";
        assert!(same_base_url(" http://localhost/v1/// ", base));
        assert!(!same_base_url(base, "https://localhost/v1"));
        assert!(!same_base_url(base, "http://other/v1"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn env(vars: &[(&str, &str)]) -> ProviderEnv {
        ProviderEnv {
            vars: vars
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect(),
            auth_file: None,
            codex_auth_file: None,
        }
    }

    fn select(vars: &[(&str, &str)]) -> ModelSelection {
        resolve_model_selection(&env(vars)).unwrap_or_else(|error| panic!("{vars:?}: {error}"))
    }

    #[test]
    fn every_name_of_a_model_selects_it() {
        let pair = |known: KnownModel| (known.provider, known.id);
        for (provider, models) in NAMED_MODELS {
            let provider = provider.as_str();
            for model in *models {
                let expected = (provider.to_owned(), model.id.to_owned());
                let route = format!("{provider}/{}", model.id);
                // A qualified route outranks the operator's provider pin.
                let selection = select(&[("OCEAN_MODEL", &route), ("OCEAN_PROVIDER", "fake")]);
                assert_eq!(selection.provider.as_str(), provider);
                assert_eq!(selection.model, model.id);
                for name in [&model.id].into_iter().chain(model.aliases) {
                    for name in [
                        name.to_string(),
                        name.to_uppercase(),
                        name.replace(['-', '.'], " "),
                    ] {
                        let qualified = format!("{provider}/{name}");
                        assert_eq!(select(&[("OCEAN_MODEL", &qualified)]), selection);
                        assert_eq!(pair(catalog_model(&qualified).unwrap()), expected);
                        let pinned = [("OCEAN_MODEL", &*name), ("OCEAN_PROVIDER", provider)];
                        assert_eq!(select(&pinned), selection);
                        // Without a provider, `auto` is Cursor's, and a model
                        // that only an API key keeps is its successor on the
                        // Codex plan.
                        if (provider == "antigravity" && name.eq_ignore_ascii_case("auto"))
                            || (provider == "openai" && model.label.is_none())
                        {
                            continue;
                        }
                        assert_eq!(select(&[("OCEAN_MODEL", &name)]), selection);
                        assert_eq!(pair(catalog_model(&name).unwrap()), expected);
                    }
                }
            }
        }
    }

    #[test]
    fn a_name_without_a_version_means_the_current_model() {
        for (name, route) in [
            ("fable", "claude-code/claude-fable-5-2"),
            ("opus", "claude-code/claude-opus-5-6"),
            ("claude-code-sonnet", "claude-code/claude-sonnet-5-6"),
            ("haiku", "claude-code/claude-haiku-5-5"),
            // The cheap model, unless pro is asked for by name.
            ("deepseek", "deepseek/deepseek-flash"),
            ("DeepSeek V4 Pro", "deepseek/deepseek-v4-pro"),
            ("gemini", "google/gemini-4-hydrogen"),
            ("glm", "glm/glm-5.4"),
            ("grok", "grok/grok-4.7"),
            ("kimi", "kimi/kimi-k3.1-pro"),
            ("kimi-coding", "kimi-coding/k3.1-pro"),
            ("minimax", "minimax/MiniMax-M3.1-Flash"),
            // Retired. Each provider names the model that took its place.
            ("gpt-5.6-sol", "openai-codex/gpt-6.2-sol"),
            ("gpt-5.6-terra", "openai-codex/gpt-6.1-terra"),
            ("codex/gpt-5.5", "openai-codex/gpt-6.2-sol"),
            ("gpt-5.4", "openai-codex/gpt-6-sol"),
            ("GPT-5.4 mini", "openai-codex/gpt-6-luna"),
            ("deepseek-reasoner", "deepseek/deepseek-flash"),
            ("gemini-2.0-flash", "google/gemini-3.6-flash"),
            ("gemini-4-argon", "google/gemini-4-carbon"),
            ("kimi-k2", "kimi/kimi-k3.1-pro"),
            ("MiniMax-M2.7", "minimax/MiniMax-M3.1-Flash"),
        ] {
            let expected = select(&[("OCEAN_MODEL", route)]);
            assert_eq!(select(&[("OCEAN_MODEL", name)]), expected, "{name}");
        }
    }

    #[test]
    fn a_model_off_the_menu_still_runs() {
        let menu = known_models();
        for id in [
            "openai/gpt-5.5",
            "claude-opus-4-8",
            "claude-code-haiku-4-5",
            "gemini-3.6-flash",
            "glm-5.2",
            "k3-256k",
            "kimi-k2.6",
        ] {
            let selection = select(&[("OCEAN_MODEL", id)]);
            assert!(!menu.iter().any(|model| model.id == selection.model));
        }
        // An API key is another way to pay, so a pinned session keeps it, and
        // the model that a plan has dropped.
        for (provider, id) in [("anthropic", "claude-opus-4-8"), ("openai", "gpt-5.6-sol")] {
            let pinned = catalog_model(&format!("{provider}/{id}")).unwrap();
            assert_eq!((&*pinned.provider, &*pinned.id), (provider, id));
        }
    }

    #[test]
    fn each_provider_has_its_own_endpoint_whatever_it_is_called() {
        for (routes, base_url) in [
            (
                &["claude-code/claude-opus-5-6", "anthropic/claude-opus-5-6"][..],
                "https://api.anthropic.com",
            ),
            (
                &["codex/gpt-6.1-sol", "openai-codex/gpt-6.1-sol"],
                "https://chatgpt.com/backend-api/codex",
            ),
            (
                &["openai/gpt-6.1-sol", "openai-chatgpt/gpt-6.1-sol"],
                "https://api.openai.com/v1",
            ),
            (
                &["gemini/gemini-4-neon", "google/gemini-4-neon"],
                "https://generativelanguage.googleapis.com",
            ),
            // A plan's login gets "insufficient balance" from the metered API.
            (&["kimi-coding/k3.1-pro"], "https://api.kimi.com/coding"),
            (
                &["moonshot/kimi-k3.1-pro", "kimi/kimi-k3.1-pro"],
                "https://api.moonshot.ai/v1",
            ),
            (
                &["zhipu/glm-5.4", "zhipuai/glm-5.4", "glm/glm-5.4"],
                "https://api.z.ai/api/coding/paas/v4",
            ),
        ] {
            for route in routes {
                let selection = select(&[("OCEAN_MODEL", route)]);
                assert_eq!(selection.base_url, base_url, "{route}");
            }
        }
    }

    #[test]
    fn limits_are_the_ones_each_provider_publishes() {
        let limits = [
            (
                &["deepseek/deepseek-v4-pro", "deepseek/deepseek-flash"][..],
                (1_000_000, 65_536),
            ),
            (
                &["openai-codex/gpt-6.2-sol", "codex/gpt-6.1-terra"],
                (500_000, 128_000),
            ),
            (
                &[
                    "openai-codex/gpt-6.3-astra",
                    "openai-codex/gpt-6-sol",
                    "codex/gpt-next",
                ],
                (272_000, 128_000),
            ),
            (
                &["openai/gpt-5.4-mini", "openai/gpt-5.2", "openai/gpt-5.1"],
                (400_000, 128_000),
            ),
            (
                &[
                    "openai/gpt-6.3-astra",
                    "openai/gpt-5.6",
                    "openai/gpt-5.5",
                    "openai-chatgpt/gpt-6.1-sol",
                    "openai-chatgpt/gpt-next",
                ],
                (1_050_000, 128_000),
            ),
            (&["openai/gpt-4o"], (128_000, 16_384)),
            (
                &["claude-code/claude-opus-5-6", "anthropic/claude-opus-4-7"],
                (1_000_000, 128_000),
            ),
            (
                &["claude-code/claude-haiku-4-5", "anthropic/claude-haiku-4-5"],
                (200_000, 64_000),
            ),
            (
                &["minimax/MiniMax-M4", "minimax/MiniMax-M3.1-Flash"],
                (1_000_000, 131_072),
            ),
            (&["minimax/MiniMax-M3"], (1_000_000, 65_536)),
            (
                &[
                    "kimi/kimi-k3.1-pro",
                    "kimi/kimi-k3",
                    "kimi-coding/k3.1-pro",
                    "kimi-coding/kimi-for-coding",
                ],
                (1_048_576, 131_072),
            ),
            (
                &[
                    "kimi-coding/k3-256k",
                    "kimi-coding/kimi-for-coding-highspeed",
                ],
                (262_144, 131_072),
            ),
            (&["kimi/kimi-k2.6"], (262_144, 32_768)),
            (
                &["glm/glm-5.4", "glm/glm-5.3-flash", "glm/glm-5.2"],
                (1_000_000, 65_536),
            ),
            (
                &["glm/glm-5.1", "glm/glm-5", "glm/glm-4.6"],
                (200_000, 65_536),
            ),
            (&["glm/glm-4.5", "glm/glm-4.5-air"], (128_000, 32_768)),
            (
                &["google/gemini-4-hydrogen", "google/gemini-helium"],
                (1_048_576, 65_536),
            ),
            (&["xai/grok-4.7"], (500_000, 128_000)),
            (&["xai/grok-4.3"], (1_000_000, 128_000)),
        ];
        with_codex_cache(None, || {
            for (routes, expected) in limits {
                for route in routes {
                    let selection = select(&[("OCEAN_MODEL", route)]);
                    let found = (selection.context_window, selection.max_output_tokens);
                    assert_eq!(found, expected, "{route}");
                }
            }
        });
    }

    #[test]
    fn efforts_are_the_levels_each_model_takes() {
        with_codex_cache(None, || {
            for (ids, levels) in [
                (
                    &[
                        "gpt-6.3-astra",
                        "gpt-6.1-sol",
                        "claude-fable-5-1",
                        "claude-opus-5-6",
                        "claude-opus-5",
                        "MiniMax-M4",
                        "a-model-from-next-year",
                    ][..],
                    &["low", "medium", "high", "xhigh", "max"][..],
                ),
                (
                    &[
                        "gpt-6.1-terra",
                        "gpt-5.6-sol",
                        "claude-sonnet-5-5",
                        "claude-haiku-5-5",
                        "claude-opus-4-8",
                    ],
                    &["off", "low", "medium", "high", "xhigh", "max"],
                ),
                (
                    &["gpt-5.5", "gpt-5.4-mini"],
                    &["off", "low", "medium", "high", "xhigh"],
                ),
                (&["gpt-5.1"], &["off", "low", "medium", "high"]),
                (&["gemini-3.6-flash"], &["minimal", "low", "medium", "high"]),
                (
                    &["claude-haiku-4-5", "claude-sonnet-4-6"],
                    &["off", "minimal", "low", "medium", "high", "xhigh"],
                ),
                (
                    &["deepseek-v4-pro", "deepseek-flash"],
                    &["off", "low", "high", "max"],
                ),
                (
                    &[
                        "glm-5.4",
                        "glm-5.3-flash",
                        "kimi-k3",
                        "k3.1-pro",
                        "kimi-for-coding",
                    ],
                    &["low", "high", "max"],
                ),
                (&["glm-5.2"], &["off", "high", "max"]),
                (&["glm-5.1", "glm-4.6", "MiniMax-M3"], &["off"]),
                (
                    &["gemini-helium"],
                    &["minimal", "low", "medium", "high", "xhigh"],
                ),
                (
                    &["gemini-4-neon", "grok-4.7", "xai/grok-4.7"],
                    &["low", "medium", "high", "xhigh"],
                ),
                (&["gemini-4-carbon", "grok-4.5"], &["low", "medium", "high"]),
                (
                    &["auto", "gpt-4o", "kimi-k2.6", "kimi-for-coding-highspeed"],
                    &[],
                ),
            ] {
                for id in ids {
                    assert_eq!(model_effort_levels(id), levels, "{id}");
                }
            }
            for row in known_models_with_readiness(&ProviderEnv::default()) {
                assert_eq!(row.effort_levels, model_effort_levels(&row.model.id));
            }
        });
    }

    #[test]
    fn openai_answers_newer_models_on_the_responses_api() {
        for (id, responses) in [
            ("gpt-6.3-astra", true),
            ("gpt-11-next", true),
            ("gpt-5.6", true),
            ("gpt-5.4", true),
            ("gpt-reserve", true),
            ("gpt-4o", false),
            ("gpt-4.1", false),
            ("ft:gpt-4.1:team::id", false),
            ("custom-gpt-model", false),
        ] {
            assert_eq!(openai_uses_responses(id), responses, "{id}");
        }
    }

    #[test]
    fn a_base_url_setting_moves_its_provider() {
        for (route, setting) in [
            ("codex/gpt-6.2-sol", ENV_CODEX_BASE_URL),
            ("minimax/MiniMax-M4", "OCEAN_MINIMAX_BASE_URL"),
            ("kimi-coding/k3.1-pro", "OCEAN_KIMI_CODING_BASE_URL"),
            ("glm/glm-5.4", "OCEAN_GLM_BASE_URL"),
            ("xai/grok-4.7", "OCEAN_XAI_BASE_URL"),
        ] {
            let address = "https://elsewhere.example/v1";
            let selection = select(&[("OCEAN_MODEL", route), (setting, address)]);
            assert_eq!(selection.base_url, address, "{route}");
        }
    }

    #[test]
    fn a_blank_setting_counts_as_unset() {
        let blank = [
            ("OCEAN_PROVIDER", " "),
            ("OCEAN_OPENAI_BASE_URL", ""),
            ("OCEAN_GLM_BASE_URL", " "),
        ];
        for model in ["glm-5.4", "opus"] {
            let mut vars = blank.to_vec();
            vars.push(("OCEAN_MODEL", model));
            assert_eq!(select(&vars), select(&[("OCEAN_MODEL", model)]));
        }
        let mut vars = blank.to_vec();
        vars.push(("OCEAN_MODEL", "not-a-known-model"));
        assert!(resolve_model_selection(&env(&vars)).is_err());
    }

    #[test]
    fn an_id_that_ocean_does_not_know_is_sent_as_written() {
        for (vars, provider) in [
            (
                &[
                    ("OCEAN_MODEL", "Org-Model_7B"),
                    ("OCEAN_OPENAI_BASE_URL", "https://models.example/v1"),
                ][..],
                ProviderId::OpenAiCompatible,
            ),
            (
                &[
                    ("OCEAN_MODEL", "Org-Model_7B"),
                    ("OCEAN_PROVIDER", "openai"),
                ],
                ProviderId::OpenAi,
            ),
            (&[("OCEAN_MODEL", "glm/Org-Model_7B")], ProviderId::Glm),
        ] {
            let selection = select(vars);
            assert_eq!(selection.provider, provider);
            assert_eq!(selection.model, "Org-Model_7B");
        }
    }

    #[test]
    fn xai_api_key_uses_the_shared_auth_file_and_env_precedence() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("auth.json");
        let mut env = env(&[("OCEAN_MODEL", "xai/grok-4.7"), ("XAI_API_KEY", "  ")]);
        env.auth_file = Some(path.clone());

        assert!(resolve_provider_config(&env).unwrap().credential.is_none());
        std::fs::write(
            &path,
            r#"{"providers":{"xai":{"api_key":"synthetic-file-key"}}}"#,
        )
        .unwrap();
        let file = resolve_provider_config(&env).unwrap().credential.unwrap();
        assert!(matches!(
            file.source,
            CredentialSource::OceanAuthFile { .. }
        ));
        assert!(file.secret.expose() == "synthetic-file-key");

        env.vars
            .insert("XAI_API_KEY".into(), " synthetic-env-key ".into());
        let env_key = resolve_provider_config(&env).unwrap().credential.unwrap();
        assert!(matches!(env_key.source, CredentialSource::Env { .. }));
        assert!(env_key.secret.expose() == "synthetic-env-key");
    }

    #[test]
    fn browser_pool_token_uses_env_then_the_auth_file_block() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("auth.json");
        let mut env = env(&[("OCEAN_BROWSER_POOL_TOKEN", "  ")]);
        env.auth_file = Some(path.clone());

        assert_eq!(resolve_browser_pool_token_from_env(&env), None);
        std::fs::write(
            &path,
            r#"{"browser-pool":{"key":" synthetic-file-token "}}"#,
        )
        .unwrap();
        assert_eq!(
            resolve_browser_pool_token_from_env(&env).as_deref(),
            Some("synthetic-file-token")
        );

        env.vars.insert(
            "OCEAN_BROWSER_POOL_TOKEN".into(),
            " synthetic-env-token ".into(),
        );
        assert_eq!(
            resolve_browser_pool_token_from_env(&env).as_deref(),
            Some("synthetic-env-token")
        );
    }

    #[test]
    fn route_tiers_preserve_qualified_and_wire_ids() {
        use ModelTier::*;
        let routes = model_routes();
        for (id, tier) in [
            ("openai-codex/codex-auto-review", Internal),
            ("openai-codex/gpt-reserve", Internal),
            ("openai-codex/gpt-5.6-luna", Legacy),
            ("openai/gpt-5.6-luna", Legacy),
            ("openai/gpt-4o", Legacy),
            ("openai/gpt-4o-mini", Legacy),
            ("kimi-coding/kimi-for-coding", Legacy),
            ("kimi-coding/kimi-for-coding-highspeed", Legacy),
            ("openai-codex/gpt-6.3-astra", Featured),
            ("openai/gpt-6.3-astra", Featured),
            ("openai/gpt-6.1-sol", Standard),
            // The newest models that a ChatGPT plan has.
            ("openai-chatgpt/gpt-6.1-sol", Featured),
            ("anthropic/claude-fable-5-2", Featured),
            ("claude-code/claude-sonnet-5-6", Featured),
            ("claude-code/claude-opus-5-6", Featured),
            ("claude-code/claude-sonnet-5-5", Standard),
            ("google/gemini-4-neon", Featured),
            ("glm/glm-5.4", Featured),
            ("glm/glm-5.3", Standard),
            ("kimi/kimi-k3.1-pro", Featured),
            ("kimi-coding/k3.1-pro", Featured),
            ("minimax/MiniMax-M4", Featured),
            ("minimax/MiniMax-M3.1-Flash", Featured),
            ("minimax/MiniMax-M3", Standard),
            ("deepseek/deepseek-flash", Featured),
            ("grok/grok-4.7", Featured),
            ("xai/grok-4.7", Featured),
            ("cursor/auto", Featured),
            ("antigravity/auto", Featured),
        ] {
            let route = routes
                .iter()
                .find(|r| r.id == id)
                .unwrap_or_else(|| panic!("{id}"));
            assert_eq!(route.tier(), tier, "{id}");
            assert_eq!(id, format!("{}/{}", route.provider, route.model_id));
        }
    }

    #[test]
    fn dynamic_tiers_are_scoped_to_the_provider_and_exact_wire_spelling() {
        let mut route = model_routes().remove(0);
        for (provider, wire, expected) in [
            ("openai-chatgpt", "gpt-5.6-preview", ModelTier::Legacy),
            ("kimi-coding", "k2.8", ModelTier::Legacy),
            ("glm", "glm-4.5-air", ModelTier::Legacy),
            ("glm", "glm-5-turbo", ModelTier::Legacy),
            ("glm", "glm-5.2", ModelTier::Legacy),
            ("glm", "glm-5.20", ModelTier::Standard),
            ("minimax", "minimax-m3", ModelTier::Standard),
            ("ollama", "gpt-reserve", ModelTier::Standard),
            ("openai-compatible", "gpt-4o", ModelTier::Standard),
            ("mesh", "org/model:Q4@studio", ModelTier::Standard),
        ] {
            route.provider = provider.into();
            route.model_id = wire.into();
            assert_eq!(route.tier(), expected, "{provider}/{wire}");
        }
    }

    #[test]
    fn qualified_routes_round_trip_wire_id_provider_and_efforts() {
        let routes = model_routes_with_readiness(&env(&[("OCEAN_PROVIDER", "openai")]));
        let mut ids = std::collections::HashSet::new();
        for route in routes {
            assert!(ids.insert(route.id.clone()), "duplicate route");
            let selection = resolve_model_selection(&env(&[
                ("OCEAN_MODEL", &route.id),
                ("OCEAN_PROVIDER", "google"),
            ]))
            .unwrap();
            assert_eq!(selection.model, route.model_id);
            assert_eq!(selection.provider.as_str(), route.provider);
            // An empty list is meaningful: the route sends no effort parameter.
            for level in &route.effort_levels {
                assert!(
                    ["off", "minimal", "low", "medium", "high", "xhigh", "max"]
                        .contains(&level.as_str()),
                    "{}: unknown effort level {level}",
                    route.id
                );
            }
        }
        for invalid in [
            "/gpt-6-astra",
            "openai/",
            "openai/x/y",
            "foreign/gpt-6-astra",
            "xai/grok-4",
            // The plan would answer a wrong id with an older model.
            "kimi-coding/k9",
        ] {
            assert!(resolve_model_selection(&env(&[("OCEAN_MODEL", invalid)])).is_err());
        }
    }

    #[test]
    fn picker_readiness_is_per_auth_route_despite_global_provider_pin() {
        let env = env(&[
            ("OCEAN_PROVIDER", "openai"),
            ("OPENAI_API_KEY", "synthetic-api-key"),
        ]);
        let routes = model_routes_with_readiness(&env);
        assert!(
            routes
                .iter()
                .find(|r| r.id == "openai/gpt-6.1-sol")
                .unwrap()
                .ready
        );
        assert!(
            !routes
                .iter()
                .find(|r| r.id == "openai-codex/gpt-6.1-sol")
                .unwrap()
                .ready
        );
        assert!(
            !routes
                .iter()
                .find(|r| r.id == "claude-code/claude-opus-5-5")
                .unwrap()
                .ready
        );
        assert!(
            !routes
                .iter()
                .find(|r| r.id == "anthropic/claude-opus-5-5")
                .unwrap()
                .ready
        );
        let legacy = known_models_with_readiness(&env);
        assert!(
            !legacy
                .iter()
                .find(|m| m.model.provider == "deepseek")
                .unwrap()
                .ready
        );
    }

    #[test]
    fn gemini_resolves_full_config_with_google_credential() {
        // A gemini model id (provider="google") must resolve to a ready
        // ProviderConfig: the Gemini-targeting api host plus a credential drawn
        // from the Google key env. This is the end-to-end registry guarantee
        // OCEAN-169 was about — without it, a Gemini turn fails at runtime.
        let config = resolve_provider_config(&env(&[
            ("OCEAN_MODEL", "gemini-4-hydrogen"),
            ("GOOGLE_API_KEY", "g-secret"),
        ]))
        .unwrap();
        assert_eq!(config.selection.provider, ProviderId::Google);
        assert_eq!(config.selection.model, "gemini-4-hydrogen");
        assert_eq!(config.selection.base_url, GOOGLE_BASE_URL);
        let credential = config
            .credential
            .as_ref()
            .expect("google key should resolve");
        assert_eq!(credential.secret.expose(), "g-secret");
        assert_eq!(
            credential.source,
            CredentialSource::Env {
                name: "GOOGLE_API_KEY".into()
            }
        );
        let readiness = config.readiness();
        assert!(readiness.ok);
        assert!(readiness.credential_present);
        assert_eq!(readiness.base_url_host, "generativelanguage.googleapis.com");
    }

    #[test]
    fn gemini_is_ready_with_canonical_gemini_api_key() {
        // The GoogleProvider (ocean-protocol) reads GEMINI_API_KEY, so the
        // registry readiness check must accept it too — otherwise an operator
        // with only GEMINI_API_KEY set fails preflight and Gemini is silently
        // unroutable despite the provider being able to authenticate.
        let config = resolve_provider_config(&env(&[
            ("OCEAN_MODEL", "gemini-4-hydrogen"),
            ("GEMINI_API_KEY", "gemini-secret"),
        ]))
        .unwrap();
        let credential = config
            .credential
            .as_ref()
            .expect("GEMINI_API_KEY should resolve");
        assert_eq!(credential.secret.expose(), "gemini-secret");
        assert_eq!(
            credential.source,
            CredentialSource::Env {
                name: "GEMINI_API_KEY".into()
            }
        );
        assert!(config.readiness().ok);
    }

    #[test]
    fn unknown_model_does_not_silently_become_openai() {
        let err =
            resolve_model_selection(&env(&[("OCEAN_MODEL", "not-a-known-model")])).unwrap_err();
        assert_eq!(
            err,
            ProviderConfigError::UnknownModel {
                model: "not-a-known-model".into()
            }
        );
    }

    #[test]
    fn explicit_openai_compatible_requires_base_url() {
        let err = resolve_model_selection(&env(&[
            ("OCEAN_PROVIDER", "openai-compatible"),
            ("OCEAN_MODEL", "custom-model"),
        ]))
        .unwrap_err();
        assert_eq!(
            err,
            ProviderConfigError::MissingBaseUrl {
                provider: "openai-compatible".into()
            }
        );
    }

    #[test]
    fn env_credential_wins_and_is_redacted() {
        let config = resolve_provider_config(&env(&[
            ("OCEAN_MODEL", "deepseek-chat"),
            ("OCEAN_DEEPSEEK_API_KEY", "secret-value"),
        ]))
        .unwrap();
        let credential = config.credential.unwrap();
        assert_eq!(credential.secret.expose(), "secret-value");
        assert_eq!(format!("{:?}", credential.secret), "<redacted>");
        assert_eq!(format!("{}", credential.secret), "<redacted>");
        assert_eq!(
            credential.source,
            CredentialSource::Env {
                name: "OCEAN_DEEPSEEK_API_KEY".into()
            }
        );
    }

    #[test]
    fn realtime_voice_credential_is_isolated_from_agent_openai_auth() {
        let dir =
            std::env::temp_dir().join(format!("ocean-realtime-auth-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auth.json");
        fs::write(
            &path,
            r#"{"openai":{"api_key":"agent-key"},"openai-codex":{"type":"oauth","access":"oauth-agent"},"openai-realtime":{"api_key":"voice-key"}}"#,
        )
        .unwrap();

        let voice_env = ProviderEnv {
            vars: BTreeMap::new(),
            auth_file: Some(path.clone()),
            codex_auth_file: None,
        };
        assert_eq!(
            resolve_openai_realtime_api_key_from_env(&voice_env).as_deref(),
            Some("voice-key")
        );

        fs::write(
            &path,
            r#"{"openai":{"api_key":"agent-key"},"openai-codex":{"type":"oauth","access":"oauth-agent"}}"#,
        )
        .unwrap();
        assert_eq!(resolve_openai_realtime_api_key_from_env(&voice_env), None);

        let env_override = ProviderEnv {
            vars: BTreeMap::from([("OPENAI_REALTIME_API_KEY".into(), "voice-env-key".into())]),
            ..voice_env
        };
        assert_eq!(
            resolve_openai_realtime_api_key_from_env(&env_override).as_deref(),
            Some("voice-env-key")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ocean_auth_file_can_supply_key() {
        let dir = std::env::temp_dir().join(format!("ocean-providers-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auth.json");
        fs::write(
            &path,
            r#"{"providers":{"deepseek":{"api_key":"file-secret"}}}"#,
        )
        .unwrap();

        let config = resolve_provider_config(&ProviderEnv {
            vars: BTreeMap::from([("OCEAN_MODEL".into(), "deepseek-chat".into())]),
            auth_file: Some(path.clone()),
            codex_auth_file: None,
        })
        .unwrap();
        let credential = config.credential.unwrap();
        assert_eq!(credential.secret.expose(), "file-secret");
        assert_eq!(
            credential.source,
            CredentialSource::OceanAuthFile {
                path: path.display().to_string()
            }
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gpt5_routes_to_codex_with_oauth_token_and_account_id() {
        let dir = std::env::temp_dir().join(format!("ocean-oauth-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auth.json");
        fs::write(
            &path,
            r#"{"openai-codex":{"type":"oauth","access":"oauth-bearer-token","refresh":"rt_x","expires":9999999999999,"accountId":"acct-123"}}"#,
        )
        .unwrap();

        let config = resolve_provider_config(&ProviderEnv {
            vars: BTreeMap::from([("OCEAN_MODEL".into(), "gpt-6.2-sol".into())]),
            auth_file: Some(path.clone()),
            codex_auth_file: None,
        })
        .unwrap();
        let credential = config.credential.expect("oauth token should resolve");
        assert_eq!(credential.secret.expose(), "oauth-bearer-token");
        assert_eq!(config.selection.provider, ProviderId::OpenAiCodex);
        assert_eq!(config.selection.model, "gpt-6.2-sol");
        assert_eq!(config.selection.base_url, CODEX_BASE_URL);
        assert_eq!(config.account_id.as_deref(), Some("acct-123"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn readiness_reports_missing_credential_without_secret() {
        let config = resolve_provider_config(&env(&[("OCEAN_MODEL", "deepseek-chat")])).unwrap();
        let readiness = config.readiness();
        assert!(!readiness.ok);
        assert!(!readiness.credential_present);
        assert_eq!(
            serde_json::to_value(&readiness).unwrap()["unready_reason"],
            "no_credential"
        );
        assert_eq!(readiness.provider, ProviderId::DeepSeek);
        assert_eq!(
            readiness.error,
            Some(ProviderConfigError::MissingCredential {
                provider: "deepseek".into()
            })
        );
    }

    #[test]
    fn fake_provider_is_ready_without_credential() {
        let config = resolve_provider_config(&env(&[("OCEAN_MODEL", "fake-ok")])).unwrap();
        let readiness = config.readiness();
        assert!(readiness.ok);
        assert!(!readiness.credential_present);
    }

    // ---- known_models() <-> resolve_model_selection() (OCEAN-369) ---------

    #[test]
    fn readiness_reflects_which_providers_have_credentials() {
        // Only deepseek gets a key: its models are ready, everyone else's are
        // not, and the flat serde shape keeps id/provider/label at top level.
        let env = env(&[("DEEPSEEK_API_KEY", "sk-test")]);
        let listed = known_models_with_readiness(&env);
        assert_eq!(listed.len(), known_models().len() + XAI_MODELS.len());
        for entry in &listed {
            let expect = entry.model.provider == "deepseek";
            assert_eq!(
                entry.ready, expect,
                "model {:?} (provider {}) readiness should be {expect}",
                entry.model.id, entry.model.provider,
            );
        }
        let json = serde_json::to_value(&listed[0]).unwrap();
        assert!(json.get("id").is_some(), "flatten keeps id top-level");
        assert!(json.get("ready").is_some());
    }

    const STUDIO_OLLAMA: &str = "http://127.0.0.1:11434/v1";

    fn studio_seat_env() -> ProviderEnv {
        env(&[
            ("OCEAN_PROVIDER", "openai-compatible"),
            ("OCEAN_OPENAI_BASE_URL", STUDIO_OLLAMA),
            ("OCEAN_OPENAI_API_KEY", "ollama"),
        ])
    }

    fn discovered(provider: &str, base_url: &str, models: &[&str]) -> Vec<DiscoveredLocalModels> {
        vec![DiscoveredLocalModels {
            provider: provider.into(),
            base_url: base_url.into(),
            models: models.iter().map(|model| (*model).into()).collect(),
            ollama_tags: BTreeMap::new(),
            served_quants: BTreeMap::new(),
            local: BTreeMap::new(),
            configured_contexts: BTreeMap::new(),
            unverified: Vec::new(),
            reachable: true,
        }]
    }

    const STUDIO_PEER: &str = "http://100.64.0.7:11434/v1";

    fn mesh_env(extra: &[(&str, &str)]) -> ProviderEnv {
        let mut vars = vec![(MESH_PEERS_ENV, "studio=http://100.64.0.7:11434/v1/")];
        vars.extend_from_slice(extra);
        env(&vars)
    }

    fn mesh_found(models: &[&str], reachable: bool) -> Vec<DiscoveredLocalModels> {
        vec![DiscoveredLocalModels {
            provider: "mesh".into(),
            base_url: STUDIO_PEER.into(),
            models: models.iter().map(|model| (*model).into()).collect(),
            ollama_tags: BTreeMap::new(),
            served_quants: BTreeMap::new(),
            local: BTreeMap::new(),
            configured_contexts: BTreeMap::new(),
            unverified: Vec::new(),
            reachable,
        }]
    }

    /// A mesh source whose relay alias and HF tag share digest `sha256:abc`
    /// while only the HF tag reported `oQ4e` at 1M context.
    fn shared_digest_mesh_found(relay: &str, hf: &str) -> Vec<DiscoveredLocalModels> {
        vec![DiscoveredLocalModels {
            provider: "mesh".into(),
            base_url: STUDIO_PEER.into(),
            models: vec![relay.into(), hf.into()],
            ollama_tags: BTreeMap::from([
                (relay.to_string(), "sha256:abc".to_string()),
                (hf.to_string(), "sha256:abc".to_string()),
            ]),
            served_quants: BTreeMap::from([(hf.to_string(), "oQ4e".to_string())]),
            local: BTreeMap::from([(
                hf.to_string(),
                LocalModelState {
                    loaded: Some(true),
                    size_bytes: None,
                    context_window: Some(1_048_576),
                    expires_at: None,
                    ..Default::default()
                },
            )]),
            configured_contexts: BTreeMap::new(),
            unverified: Vec::new(),
            reachable: true,
        }]
    }

    #[test]
    fn served_quant_is_carried_across_grouped_aliases() {
        let env = mesh_env(&[]);
        let relay = "qwen4-uncensored:35b-a3b-q4km";
        let hf = "hf.co/OpenUncensored/Qwen4-35B-A3B-Uncensored-GGUF:Q4_K_M";
        let found = shared_digest_mesh_found(relay, hf);
        let routes = discovered_model_routes(&env, &found);
        assert_eq!(routes.len(), 1, "one digest group is one picker entry");
        assert_eq!(routes[0].id, format!("mesh/{relay}@studio"));
        assert_eq!(
            routes[0].label,
            "Qwen4 Uncensored 35B A3B · oQ4e · Studio · 1M ctx"
        );
    }

    #[test]
    fn a_served_quant_alone_never_merges_different_models() {
        let env = mesh_env(&[]);
        // The daemon fills served_quants from /api/show on a peer that
        // answers it but publishes no /api/tags digests.
        let qwen = "qwen:7b-q4_K_M";
        let llama = "llama:8b-q4_K_M";
        let found = vec![DiscoveredLocalModels {
            provider: "mesh".into(),
            base_url: STUDIO_PEER.into(),
            models: vec![qwen.into(), llama.into()],
            ollama_tags: BTreeMap::new(),
            served_quants: BTreeMap::from([
                (qwen.to_string(), "Q4_K_M".to_string()),
                (llama.to_string(), "Q4_K_M".to_string()),
            ]),
            local: BTreeMap::new(),
            configured_contexts: BTreeMap::new(),
            unverified: Vec::new(),
            reachable: true,
        }];
        let routes = discovered_model_routes(&env, &found);
        assert_eq!(
            routes.len(),
            2,
            "the same quantization on two models is still two entries"
        );
        assert_eq!(found[0].picker_model_count(), 2);
        let ids: Vec<_> = routes.iter().map(|route| route.id.as_str()).collect();
        assert_eq!(
            ids,
            ["mesh/qwen:7b-q4_K_M@studio", "mesh/llama:8b-q4_K_M@studio"]
        );
        assert_eq!(routes[0].label, "Qwen 7B · Q4_K_M · Studio");
        assert_eq!(routes[1].label, "Llama 8B · Q4_K_M · Studio");
    }

    #[test]
    fn an_alias_without_a_digest_joins_its_same_named_digest_group() {
        let env = mesh_env(&[]);
        // The daemon reaches /api/show on the registry id only, so only that
        // id carries a /api/tags digest and a reported quantization.
        let tagged = "qwen3-8b:Q4_K_M";
        let alias = "qwen3-8b:q4km";
        let found = DiscoveredLocalModels {
            provider: "mesh".into(),
            base_url: STUDIO_PEER.into(),
            models: vec![alias.into(), tagged.into()],
            ollama_tags: BTreeMap::from([(tagged.to_string(), "sha256:abc".to_string())]),
            served_quants: BTreeMap::from([(tagged.to_string(), "Q4_K_M".to_string())]),
            local: BTreeMap::new(),
            configured_contexts: BTreeMap::new(),
            unverified: Vec::new(),
            reachable: true,
        };
        assert_eq!(
            found.picker_model_count(),
            2,
            "an unreported quantization is no evidence of the same weights"
        );

        let found = DiscoveredLocalModels {
            served_quants: BTreeMap::from([
                (alias.to_string(), "Q4_K_M".to_string()),
                (tagged.to_string(), "Q4_K_M".to_string()),
            ]),
            ..found
        };
        assert_eq!(
            found.picker_model_count(),
            1,
            "same model name and quantization share the known digest group"
        );
        let routes = discovered_model_routes(&env, std::slice::from_ref(&found));
        let ids: Vec<_> = routes.iter().map(|route| route.id.as_str()).collect();
        assert_eq!(ids, [format!("mesh/{alias}@studio")]);
        assert_eq!(routes[0].label, "Qwen3 8b · Q4_K_M · Studio");

        // A different model name is a different model, whatever its quant.
        let mut other = found.clone();
        other.models.push("mimo:7b-q4km".into());
        other
            .served_quants
            .insert("mimo:7b-q4km".into(), "Q4_K_M".into());
        assert_eq!(
            other.picker_model_count(),
            2,
            "an unrelated model stays listed"
        );
        let routes = discovered_model_routes(&env, std::slice::from_ref(&other));
        assert_eq!(routes.len(), 2);
        assert!(routes
            .iter()
            .any(|route| route.id == "mesh/mimo:7b-q4km@studio"));
    }

    #[test]
    fn mesh_peers_parse_named_urls_and_reject_the_rest() {
        let (peers, rejected) = parse_mesh_peers(
            " studio = http://100.64.0.7:11434/v1/ , mini=https://mini.example.ts.net:8443/v1,\
             Bad=http://x, nourl=, =http://y, creds=http://u:p@host/v1, ftp=ftp://host, \
             studio=http://again, bare",
        );
        assert_eq!(
            peers,
            [
                MeshPeer {
                    name: "studio".into(),
                    base_url: STUDIO_PEER.into()
                },
                MeshPeer {
                    name: "mini".into(),
                    base_url: "https://mini.example.ts.net:8443/v1".into()
                },
            ]
        );
        assert_eq!(
            rejected,
            [
                "Bad=http://x",
                "nourl=",
                "=http://y",
                "creds=http://u:p@host/v1",
                "ftp=ftp://host",
                "studio=http://again",
                "bare"
            ]
        );
        assert_eq!(parse_mesh_peers(""), (Vec::new(), Vec::new()));
    }

    #[test]
    fn mesh_peer_name_accepts_lowercase_slugs_up_to_64_bytes() {
        for name in ["studio", "m4_max-2", &"a".repeat(64)] {
            assert!(mesh_peer_name(name), "{name}");
        }
        for name in [
            "",
            &"a".repeat(65),
            "Studio",
            "stu dio",
            "stu.dio",
            "stud\u{e9}o",
        ] {
            assert!(!mesh_peer_name(name), "{name}");
        }
    }

    #[test]
    fn mesh_peer_url_accepts_plain_http_urls_and_rejects_the_rest() {
        for url in ["http://10.0.0.2:11434/v1", "https://host"] {
            assert!(mesh_peer_url(url), "{url}");
        }
        for url in [
            "ftp://host",
            "http://",
            "http:///path",
            "http://user:pw@host",
            "http://host/a@b",
            "http://ho st",
            "http://host\t/v1",
            "http://host\n",
            "HTTP://host",
        ] {
            assert!(!mesh_peer_url(url), "{url:?}");
        }
    }

    #[test]
    fn a_mesh_selection_keeps_its_peer_and_sends_the_bare_model() {
        let env = mesh_env(&[]);
        for spec in [
            "mesh/qwen3.8:27b-nvfp4@studio",
            "qwen3.8:27b-nvfp4@studio",
            " mesh/qwen3.8:27b-nvfp4@studio ",
        ] {
            let mut probe = env.clone();
            probe.vars.insert("OCEAN_MODEL".into(), spec.into());
            let selection = resolve_model_selection(&probe).unwrap();
            assert_eq!(selection.provider, ProviderId::Mesh, "{spec}");
            assert_eq!(selection.model, "qwen3.8:27b-nvfp4@studio", "{spec}");
            assert_eq!(selection.base_url, STUDIO_PEER, "{spec}");
            assert_eq!(mesh_wire_model(&selection.model), "qwen3.8:27b-nvfp4");
            // Keyless and ready: the peer's trust boundary is the tailnet.
            let config = resolve_provider_config(&probe).unwrap();
            assert!(config.credential.is_none());
            assert!(config.readiness().ok);
        }
        // Model names may contain slashes and colons.
        let mut probe = env.clone();
        probe.vars.insert(
            "OCEAN_MODEL".into(),
            "mesh/hf.co/Org/M-GGUF:Q4_K_M@studio".into(),
        );
        let selection = resolve_model_selection(&probe).unwrap();
        assert_eq!(mesh_wire_model(&selection.model), "hf.co/Org/M-GGUF:Q4_K_M");
    }

    #[test]
    fn mesh_routing_never_captures_other_selections() {
        let env = mesh_env(&[]);
        let resolve = |spec: &str| {
            let mut probe = env.clone();
            probe.vars.insert("OCEAN_MODEL".into(), spec.into());
            resolve_model_selection(&probe)
        };
        // An explicitly local route stays local even with an `@`.
        assert_eq!(
            resolve("ollama/x@studio").unwrap().provider,
            ProviderId::Ollama
        );
        // A peer that is not configured is not the mesh's.
        assert_ne!(
            resolve("deepseek-v4-pro@elsewhere")
                .map(|s| s.provider)
                .ok(),
            Some(ProviderId::Mesh)
        );
        assert_eq!(
            resolve("mesh/x@elsewhere"),
            Err(ProviderConfigError::MissingBaseUrl {
                provider: "mesh".into()
            })
        );
        // Without OCEAN_MESH_PEERS nothing routes to the mesh.
        assert_eq!(
            resolve_model_selection(&env_with_model("mesh/x@studio")),
            Err(ProviderConfigError::MissingBaseUrl {
                provider: "mesh".into()
            })
        );
        assert_eq!(
            resolve("deepseek-v4-pro").unwrap().provider,
            ProviderId::DeepSeek
        );
    }

    fn env_with_model(model: &str) -> ProviderEnv {
        env(&[("OCEAN_MODEL", model)])
    }

    #[test]
    fn mesh_peers_are_discovery_sources_without_credentials() {
        let sources = local_model_sources(&mesh_env(&[("OPENAI_API_KEY", "sk-not-for-peers")]));
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].provider, ProviderId::Mesh);
        assert_eq!(sources[0].base_url, STUDIO_PEER);
        assert!(sources[0].bearer.is_none());
    }

    #[test]
    fn discovered_local_model_labels_preserve_names_and_variants() {
        for (tag, label) in [
            ("ui-tars-1.5:7b-q8", "Ui Tars 1.5 7B · Q8_0"),
            (
                "hf.co/mradermacher/UI-TARS-1.5-7B-GGUF:Q8_0",
                "UI TARS 1.5 7B · Q8_0",
            ),
            (
                "glm-4.7-flash-heretic:q4-k-m",
                "Glm 4.7 Flash Heretic · Q4_K_M",
            ),
            (
                "hf.co/bartowski/jtl11_GLM-4.7-Flash-heretic-GGUF:Q4_K_M",
                "jtl11 GLM 4.7 Flash heretic · Q4_K_M",
            ),
            (
                "qwen4-uncensored:35b-a3b-q4km",
                "Qwen4 Uncensored 35B A3B · Q4_K_M",
            ),
            (
                "hf.co/OpenUncensored/Qwen4-35B-A3B-Uncensored-GGUF:Q4_K_M",
                "Qwen4 35B A3B Uncensored · Q4_K_M",
            ),
            ("qwen38-oblit:27b-q4km", "Qwen38 Oblit 27B · Q4_K_M"),
            (
                "hf.co/OBLITERATUS/Qwen3.8-27B-OBLITERATED:Q4_K_M",
                "Qwen3.8 27B OBLITERATED · Q4_K_M",
            ),
            ("qwen3.8:27b-nvfp4", "Qwen3.8 27B · NVFP4"),
            (
                "inkling-2-mini:26b-a5b-nvfp4",
                "Inkling 2 Mini 26B A5B · NVFP4",
            ),
            ("mimo-v2.6:9b-nvfp4", "Mimo V2.6 9B · NVFP4"),
            ("seatC", "SeatC"),
        ] {
            assert_eq!(
                local_model_label(tag, "studio"),
                format!("{label} · Studio")
            );
        }
    }

    #[test]
    fn local_model_label_with_quant_overrides_the_variant_only() {
        for (tag, quantization, label) in [
            (
                "qwen3.8:27b-nvfp4",
                Some("oQ4e"),
                "Qwen3.8 27B · oQ4e · Studio",
            ),
            ("qwen3.8:27b-nvfp4", None, "Qwen3.8 27B · NVFP4 · Studio"),
            ("seatC", Some("Q8_0"), "SeatC · Q8_0 · Studio"),
            ("qwen3.8:27b-nvfp4", Some(""), "Qwen3.8 27B · Studio"),
            (
                "hf.co/org/Qwen4-35B-GGUF:Q4_K_M",
                Some("oQ4e"),
                "Qwen4 35B · oQ4e · Studio",
            ),
            (
                "hf.co/org/Qwen4-35B-GGUF:Q4_K_M",
                None,
                "Qwen4 35B · Q4_K_M · Studio",
            ),
        ] {
            assert_eq!(
                local_model_label_with_quant(tag, "studio", quantization),
                label,
                "{tag} {quantization:?}"
            );
        }
        assert_eq!(
            local_model_label_with_quant("hf.co/org/Qwen4-GGUF:Q4_K_M", "mesh", Some("oQ4e")),
            "Qwen4 · oQ4e · Mesh"
        );
    }

    #[test]
    fn local_model_label_with_quant_hugging_face_branch_strips_gguf_and_maps_oq4e() {
        for (tag, label) in [
            ("hf.co/org/Qwen4-GGUF:oq4e", "Qwen4 · oQ4e · Studio"),
            ("hf.co/org/Qwen4-GGUF:oq4e-mtp", "Qwen4 · oQ4e · Studio"),
            ("hf.co/org/Qwen4-GGUF:OQ4E_MTP", "Qwen4 · oQ4e · Studio"),
            (
                "hf.co/org/My_Model_GGUF:Q4_K_M",
                "My Model · Q4_K_M · Studio",
            ),
            ("hf.co/org/Plain-Repo:Q8_0", "Plain Repo · Q8_0 · Studio"),
            // The Hugging Face branch keeps an unrecognised variant verbatim.
            ("hf.co/org/Qwen4-GGUF:q4_k_m", "Qwen4 · q4_k_m · Studio"),
            // A nested owner path is not a Hugging Face repo tag; the generic branch titles it.
            (
                "hf.co/org/sub/Repo-GGUF:Q4_K_M",
                "Hf.co/org/sub/Repo GGUF · Q4_K_M · Studio",
            ),
        ] {
            assert_eq!(
                local_model_label_with_quant(tag, "studio", None),
                label,
                "{tag}"
            );
        }
        assert_eq!(
            local_model_label_with_quant("hf.co/org/Qwen4-GGUF:oq4e", "studio", Some("Q8_0")),
            "Qwen4 · Q8_0 · Studio"
        );
    }

    #[test]
    fn served_quant_replaces_only_the_variant_quant_keeping_size_parts() {
        for accepted in [
            "q4", "q4km", "q4_k_m", "q4-k-m", "q6-k", "q8-0", "q4-0-4-8", "iq4xs", "iq4-xs",
            "iq3-xxs", "iq4-nl", "nvfp4", "mxfp4", "fp16", "fp8", "bf16", "f16", "f8", "oq4e",
            "oq4e-mtp", "oq4e_mtp", "omxfp4", "onvfp4", "ofp16",
        ] {
            assert!(looks_like_quant(accepted), "should accept {accepted}");
        }
        for rejected in ["35b", "a3b", "qwen"] {
            assert!(!looks_like_quant(rejected), "should reject {rejected}");
        }

        assert_eq!(quant_parts(&["q4", "k", "m", "instruct"]), 3);
        assert_eq!(quant_parts(&["q6", "k", "instruct"]), 2);
        assert_eq!(quant_parts(&["iq4", "xs", "instruct"]), 2);
        assert_eq!(quant_parts(&["oq4e", "mtp", "instruct"]), 2);
        assert_eq!(quant_parts(&["q4", "0", "4", "8", "instruct"]), 4);
        assert_eq!(quant_parts(&["mxfp4", "mtp", "instruct"]), 2);

        for (tag, expected) in [
            (
                "qwen4-uncensored:35b-a3b-q4km",
                "qwen4-uncensored:35b-a3b-oQ4e",
            ),
            (
                "qwen4-uncensored:35b-a3b-q4-k-m-instruct",
                "qwen4-uncensored:35b-a3b-oQ4e-instruct",
            ),
            (
                "qwen4-uncensored:35b-a3b-instruct-iq4-xs",
                "qwen4-uncensored:35b-a3b-instruct-oQ4e",
            ),
            (
                "hf.co/OpenUncensored/Qwen4-35B-A3B-Uncensored-GGUF:Q4_K_M",
                "hf.co/OpenUncensored/Qwen4-35B-A3B-Uncensored-GGUF:oQ4e",
            ),
            ("qwen4-uncensored", "qwen4-uncensored:oQ4e"),
            (
                "qwen4-uncensored:35b-a3b-instruct",
                "qwen4-uncensored:35b-a3b-instruct-oQ4e",
            ),
        ] {
            assert_eq!(replace_tag_quant(tag, "oQ4e"), expected);
        }

        let rewritten = replace_tag_quant("qwen4-uncensored:35b-a3b-q4km", "oQ4e");
        assert_eq!(
            local_model_label(&rewritten, "studio"),
            "Qwen4 Uncensored 35B A3B · oQ4e · Studio"
        );
        for spelling in ["oq4e", "oq4e-mtp", "oq4e_mtp"] {
            assert_eq!(
                local_model_label(&format!("hf.co/org/Qwen4-GGUF:{spelling}"), "studio"),
                "Qwen4 · oQ4e · Studio"
            );
        }
    }

    #[test]
    fn discovered_mesh_models_are_routes_that_round_trip_with_their_peer() {
        let env = mesh_env(&[("OCEAN_PROVIDER", "ollama")]);
        let found = mesh_found(&["qwen3.8:27b-nvfp4", "mimo-v2.6:9b-nvfp4"], true);
        let routes = discovered_model_routes(&env, &found);
        let ids: Vec<_> = routes.iter().map(|route| route.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "mesh/qwen3.8:27b-nvfp4@studio",
                "mesh/mimo-v2.6:9b-nvfp4@studio"
            ]
        );
        for route in &routes {
            assert!(route.ready);
            assert_eq!(route.provider, "mesh");
            assert!(route.label.ends_with(" · Studio"), "{}", route.label);
            // A session pin stores (model_id, provider) and rebuilds the route.
            let known = catalog_model(&route.id).expect("mesh route is a catalog id");
            assert_eq!(known.id, route.model_id);
            assert_eq!(known.provider, "mesh");
            let mut probe = env.clone();
            probe.vars.insert(
                "OCEAN_MODEL".into(),
                format!("{}/{}", known.provider, known.id),
            );
            let selection = resolve_model_selection(&probe).unwrap();
            assert_eq!(selection.provider, ProviderId::Mesh);
            assert_eq!(selection.model, route.model_id);
            assert_eq!(selection.base_url, STUDIO_PEER);
        }
        let bare: Vec<_> = discovered_ready_models(&env, &found)
            .into_iter()
            .map(|model| (model.model.id, model.ready))
            .collect();
        assert_eq!(
            bare,
            [
                ("qwen3.8:27b-nvfp4@studio".to_string(), true),
                ("mimo-v2.6:9b-nvfp4@studio".to_string(), true)
            ]
        );
    }

    #[test]
    fn an_unreachable_peer_lists_its_models_as_unavailable() {
        let env = mesh_env(&[]);
        let found = mesh_found(&["qwen3.8:27b-nvfp4"], false);
        let routes = discovered_model_routes(&env, &found);
        assert_eq!(routes.len(), 1);
        assert!(!routes[0].ready, "shown, but not selectable as ready");
        assert!(discovered_ready_models(&env, &found)
            .iter()
            .all(|model| !model.ready));
        // Reachability gates mesh routes only; a local listing is unchanged.
        let mut local = discovered(
            "ollama",
            "http://127.0.0.1:11434/v1",
            &["qwen3.8:27b-nvfp4"],
        );
        local[0].reachable = false;
        let mut local_env = env_with_model("x");
        local_env.vars.insert(
            "OCEAN_OLLAMA_BASE_URL".into(),
            "http://127.0.0.1:11434/v1".into(),
        );
        assert!(discovered_model_routes(&local_env, &local)
            .iter()
            .all(|route| route.ready));
    }

    #[test]
    fn mesh_selection_is_checked_against_the_peer_listing() {
        let env = mesh_env(&[]);
        let found = mesh_found(&["qwen3.8:27b-nvfp4"], true);
        assert_eq!(
            check_local_selection(&env, "mesh/qwen3.8:27b-nvfp4@studio", &found),
            LocalSelectionCheck::Served
        );
        assert_eq!(
            check_local_selection(&env, "mesh/gone:7b@studio", &found),
            LocalSelectionCheck::NotServed {
                provider: "mesh".into(),
                base_url: STUDIO_PEER.into(),
                model: "gone:7b@studio".into(),
            }
        );
        assert_eq!(
            check_local_selection(&env, "mesh/qwen3.8:27b-nvfp4@studio", &[]),
            LocalSelectionCheck::Unverified
        );
    }

    #[test]
    fn a_mesh_model_whose_lookup_has_not_completed_is_not_refused() {
        let env = mesh_env(&[]);
        let mut found = mesh_found(&["qwen3.8:27b-nvfp4"], true);
        found[0].unverified = vec!["mimo-v2.6:9b-nvfp4".into()];
        assert_eq!(
            check_local_selection(&env, "mesh/mimo-v2.6:9b-nvfp4@studio", &found),
            LocalSelectionCheck::Unverified
        );
        assert!(matches!(
            check_local_selection(&env, "mesh/gone:7b@studio", &found),
            LocalSelectionCheck::NotServed { .. }
        ));
        assert_eq!(
            local_route_listed(&env, "mesh/mimo-v2.6:9b-nvfp4@studio", &found),
            None,
            "the picker keeps its route"
        );
        assert_eq!(
            local_route_listed(&env, "mesh/gone:7b@studio", &found),
            Some(false)
        );
        assert_eq!(
            discovered_bare_model(&env, "mimo-v2.6:9b-nvfp4", &found),
            BareLocalModel::NeedsQualifiedId(vec!["mesh/mimo-v2.6:9b-nvfp4@studio".into()]),
            "a bare id finds it like a listed one"
        );
    }

    #[test]
    fn a_mesh_session_never_falls_back_to_a_hosted_model() {
        let env = mesh_env(&[
            ("DEEPSEEK_API_KEY", "sk-test"),
            (ENV_PROVIDER_FALLBACK, "deepseek-v4-pro"),
        ]);
        assert!(fallback_candidates(&env, &ProviderId::Mesh).is_empty());
    }

    #[test]
    fn a_stuck_mesh_peer_falls_back_only_to_other_local_routes() {
        let env = env(&[
            (
                MESH_PEERS_ENV,
                "studio-fast=http://100.64.0.7:8001/v1,studio=http://100.64.0.7:11434/v1",
            ),
            ("DEEPSEEK_API_KEY", "sk-test"),
            (
                ENV_LOCAL_FALLBACK,
                "mesh/qwen:35b@studio-fast, deepseek-v4-pro, mesh/qwen:35b@studio, mesh/qwen:35b@studio",
            ),
        ]);
        let failed = ModelSelection {
            provider: ProviderId::Mesh,
            model: "qwen:35b@studio-fast".into(),
            base_url: "http://100.64.0.7:8001/v1".into(),
            context_window: 16_384,
            max_output_tokens: 2_048,
        };
        let routes: Vec<_> = fallback_candidates_for(&env, &failed)
            .into_iter()
            .map(|c| {
                (
                    c.selection.provider,
                    c.selection.model,
                    c.selection.base_url,
                )
            })
            .collect();
        assert_eq!(
            routes,
            vec![(
                ProviderId::Mesh,
                "qwen:35b@studio".to_string(),
                "http://100.64.0.7:11434/v1".to_string()
            )],
            "the same route, a hosted model and duplicates are all skipped"
        );
        let unset = mesh_env(&[("DEEPSEEK_API_KEY", "sk-test")]);
        assert!(fallback_candidates_for(&unset, &failed).is_empty());
    }

    const OWN_SERVER: &str = "http://192.168.1.20:8110/v1";

    fn own_server_env(extra: &[(&str, &str)]) -> ProviderEnv {
        let mut vars = vec![
            ("OCEAN_PROVIDER", "openai-compatible"),
            ("OCEAN_MODEL", "qwen4"),
            ("OCEAN_OPENAI_BASE_URL", OWN_SERVER),
            ("OCEAN_OPENAI_API_KEY", "local"),
            ("DEEPSEEK_API_KEY", "sk-test"),
            (ENV_PROVIDER_FALLBACK, "deepseek-v4-pro"),
        ];
        vars.extend_from_slice(extra);
        env(&vars)
    }

    /// Which addresses count is held by a table in `ocean-protocol`'s
    /// `local_route` tests, for this crate's rule and that one's.
    #[test]
    fn a_server_on_the_operators_network_never_falls_back_to_a_hosted_model() {
        let env = own_server_env(&[]);
        let configured = resolve_provider_config(&env).unwrap().selection;
        assert_eq!(configured.provider, ProviderId::OpenAiCompatible);
        for (base_url, local) in [
            (OWN_SERVER, true),
            ("http://127.0.0.1:8110/v1", true),
            ("http://studio.example.ts.net:8110/v1", true),
            ("https://api.example.com/v1", false),
        ] {
            let failed = ModelSelection {
                base_url: base_url.into(),
                ..configured.clone()
            };
            assert_eq!(is_local_selection(&failed), local, "{base_url}");
            let hosted = fallback_candidates_for(&env, &failed);
            assert_eq!(hosted.is_empty(), local, "{base_url}");
        }
    }

    #[test]
    fn a_server_on_the_operators_network_can_be_a_local_fallback_target() {
        let env = env(&[
            ("OCEAN_OPENAI_BASE_URL", OWN_SERVER),
            ("OCEAN_OPENAI_API_KEY", "local"),
            ("DEEPSEEK_API_KEY", "sk-test"),
            (
                ENV_LOCAL_FALLBACK,
                "deepseek-v4-pro, openai-compatible/qwen4, openai-compatible/qwen4",
            ),
        ]);
        let failed = ModelSelection {
            provider: ProviderId::Ollama,
            model: "z".into(),
            base_url: "http://127.0.0.1:11434/v1".into(),
            context_window: 16_384,
            max_output_tokens: 2_048,
        };
        let routes: Vec<_> = fallback_candidates_for(&env, &failed)
            .into_iter()
            .map(|c| {
                (
                    c.selection.provider,
                    c.selection.model,
                    c.selection.base_url,
                )
            })
            .collect();
        assert_eq!(
            routes,
            vec![(
                ProviderId::OpenAiCompatible,
                "qwen4".to_string(),
                OWN_SERVER.to_string()
            )]
        );
        // The failed route itself is never its own fallback.
        let itself = own_server_env(&[(ENV_LOCAL_FALLBACK, "openai-compatible/qwen4")]);
        let failed = resolve_provider_config(&itself).unwrap().selection;
        assert!(fallback_candidates_for(&itself, &failed).is_empty());
    }

    #[test]
    fn a_local_route_with_a_login_hub_never_widens_to_hosted_logins() {
        let env = own_server_env(&[
            (LOGIN_HUB_URL_ENV, "http://127.0.0.1:9"),
            (LOGIN_HUB_KEY_ENV, "operator-test-key"),
            ("XAI_API_KEY", "local-xai-key"),
        ]);
        let failed = resolve_provider_config(&env).unwrap();
        assert!(turn_fallback_candidates(&env, &failed, |_| true).is_empty());
        let listed = own_server_env(&[
            (LOGIN_HUB_URL_ENV, "http://127.0.0.1:9"),
            (LOGIN_HUB_KEY_ENV, "operator-test-key"),
            ("XAI_API_KEY", "local-xai-key"),
            (ENV_LOCAL_FALLBACK, "ollama/z, xai/grok-4"),
        ]);
        let routes: Vec<_> = turn_fallback_candidates(&listed, &failed, |_| true)
            .into_iter()
            .map(|c| c.selection.provider)
            .collect();
        assert!(
            routes.iter().all(|p| *p == ProviderId::Ollama),
            "{routes:?}"
        );
    }

    #[test]
    fn mesh_routes_take_operator_context_windows() {
        let env = mesh_env(&[
            ("OCEAN_MODEL", "mesh/qwen3.8:27b-nvfp4@studio"),
            (
                "OCEAN_LOCAL_CONTEXT_WINDOWS",
                r#"{"mesh/qwen3.8:27b-nvfp4@studio": 131072}"#,
            ),
        ]);
        assert_eq!(
            resolve_model_selection(&env).unwrap().context_window,
            131_072
        );
    }

    #[test]
    fn discovery_sources_follow_operator_configuration_only() {
        assert!(
            local_model_sources(&env(&[])).is_empty(),
            "an unconfigured daemon must not probe default local addresses"
        );

        let sources = local_model_sources(&studio_seat_env());
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].provider, ProviderId::OpenAiCompatible);
        assert_eq!(sources[0].base_url, STUDIO_OLLAMA);
        assert_eq!(
            sources[0].bearer.as_ref().map(SecretString::expose),
            Some("ollama")
        );
        assert!(!format!("{sources:?}").contains("\"ollama\""));

        let sources = local_model_sources(&env(&[
            ("OCEAN_OLLAMA_MODELS", "mimo:9b"),
            ("OCEAN_LLAMA_CPP_BASE_URL", "http://127.0.0.1:8103/v1"),
        ]));
        let listed: Vec<_> = sources
            .iter()
            .map(|source| (source.provider.as_str(), source.base_url.as_str()))
            .collect();
        assert_eq!(
            listed,
            [
                ("ollama", "http://127.0.0.1:11434/v1"),
                ("llama-cpp", "http://127.0.0.1:8103/v1"),
            ]
        );
        assert!(sources.iter().all(|source| source.bearer.is_none()));
    }

    #[test]
    fn discovered_routes_resolve_back_to_their_provider_and_base_url() {
        let env = studio_seat_env();
        let names = [
            "qwen3.8:27b-nvfp4",
            "seatC",
            "hf.co/Org/Model_GGUF:Q4_K_M",
            "has space",
        ];
        let found = discovered("openai-compatible", STUDIO_OLLAMA, &names);
        let routes = discovered_model_routes(&env, &found);
        let ids: Vec<_> = routes.iter().map(|route| route.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "openai-compatible/qwen3.8:27b-nvfp4",
                "openai-compatible/seatC",
                "openai-compatible/hf.co/Org/Model_GGUF:Q4_K_M",
            ],
            "an id the resolver cannot send verbatim is not listed"
        );
        for route in &routes {
            assert!(route.ready);
            assert_eq!(route.provider, "openai-compatible");
            assert!(route.effort_levels.is_empty());
            // The picker id, and the id a session pin stores, both round-trip.
            let known = catalog_model(&route.id).expect("discovered route is a catalog id");
            assert_eq!(known.id, route.model_id);
            assert_eq!(known.provider, "openai-compatible");
            let mut probe = env.clone();
            probe.vars.insert("OCEAN_MODEL".into(), route.id.clone());
            // A session pin is resolved without the daemon's ambient provider.
            for ambient in [true, false] {
                if !ambient {
                    probe.vars.remove("OCEAN_PROVIDER");
                }
                let selection = resolve_model_selection(&probe).unwrap();
                assert_eq!(selection.provider, ProviderId::OpenAiCompatible);
                assert_eq!(selection.model, route.model_id);
                assert_eq!(selection.base_url, STUDIO_OLLAMA);
            }
        }

        // No credential: still listed, but not ready.
        let mut keyless = env.clone();
        keyless.vars.remove("OCEAN_OPENAI_API_KEY");
        let routes = discovered_model_routes(&keyless, &found);
        assert_eq!(routes.len(), 3);
        assert!(routes.iter().all(|route| !route.ready));

        // A list discovered at another base URL does not describe this daemon.
        let elsewhere = discovered("openai-compatible", "http://127.0.0.1:1/v1", &names);
        assert!(discovered_model_routes(&env, &elsewhere).is_empty());

        // Keyless local providers are ready as discovered.
        let local = env_local();
        let routes = discovered_model_routes(
            &local,
            &discovered("llama-cpp", "http://127.0.0.1:8103/v1", &["seatC"]),
        );
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].id, "llama-cpp/seatC");
        assert!(routes[0].ready);
    }

    fn env_local() -> ProviderEnv {
        env(&[
            ("OCEAN_OLLAMA_MODELS", "pinned:1b"),
            ("OCEAN_LLAMA_CPP_BASE_URL", "http://127.0.0.1:8103/v1"),
        ])
    }

    #[test]
    fn discovered_legacy_entries_keep_the_bare_id_contract() {
        let found = discovered(
            "openai-compatible",
            STUDIO_OLLAMA,
            &["qwen3.8:27b-nvfp4", "seatC", "hf.co/Org/Model:Q4", "gpt-4o"],
        );
        // Under the ambient provider pin a bare id is sent verbatim, so it is
        // listed; a slashed id is reachable only through its qualified route,
        // and a static catalog id is never shadowed.
        let env = studio_seat_env();
        let models = discovered_ready_models(&env, &found);
        let ids: Vec<_> = models.iter().map(|model| model.model.id.as_str()).collect();
        assert_eq!(ids, ["qwen3.8:27b-nvfp4", "seatC"]);
        for model in &models {
            assert!(model.ready);
            assert_eq!(model.model.provider, "openai-compatible");
            assert_eq!(
                model.credential_source,
                Some(CredentialSource::Env {
                    name: "OCEAN_OPENAI_API_KEY".into()
                })
            );
            let mut probe = env.clone();
            probe
                .vars
                .insert("OCEAN_MODEL".into(), model.model.id.clone());
            let selection = resolve_model_selection(&probe).unwrap();
            assert_eq!(selection.model, model.model.id);
            assert_eq!(selection.provider.as_str(), model.model.provider);
        }

        // The endpoint also gets every unknown name when nothing is pinned.
        let mut unpinned = env.clone();
        unpinned.vars.remove("OCEAN_PROVIDER");
        let models = discovered_ready_models(&unpinned, &found);
        let ids: Vec<_> = models.iter().map(|model| model.model.id.as_str()).collect();
        assert_eq!(ids, ["qwen3.8:27b-nvfp4", "seatC"]);
    }

    #[test]
    fn a_bare_id_is_pinned_as_the_local_route_the_daemon_already_gives_it() {
        let name = "qwen4-uncensored:35b-a3b-q4km";
        let route = |env: &ProviderEnv, bare: &str, found: &[DiscoveredLocalModels]| {
            match discovered_bare_model(env, bare, found) {
                BareLocalModel::Route(known) => Some((known.provider, known.id)),
                _ => None,
            }
        };
        // The seat's own endpoint: the bare id `GET /v1/models` lists is the
        // pair its qualified route pins, and the route a turn with the same
        // bare `model_id` takes.
        let seat = studio_seat_env();
        let found = discovered("openai-compatible", STUDIO_OLLAMA, &[name, "seatC"]);
        assert!(
            catalog_model(name).is_none(),
            "the static catalog alone does not know a discovered bare id"
        );
        assert_eq!(
            route(&seat, name, &found),
            Some(("openai-compatible".into(), name.into()))
        );
        // The endpoint answered and does not serve it, or it is no model name.
        for refused in ["qwen4-uncensored:long-context", "has space", ""] {
            assert_eq!(
                discovered_bare_model(&seat, refused, &found),
                BareLocalModel::NotServed,
                "{refused}"
            );
        }
        // No usable listing: discovery can veto a route, never the lack of one.
        assert_eq!(
            route(&seat, name, &[]),
            Some(("openai-compatible".into(), name.into()))
        );

        // A mesh model's listed bare id keeps its peer. The wire id alone
        // routes nowhere on this daemon, so it gets the qualified id back.
        let mesh = mesh_env(&[]);
        let found = mesh_found(&["qwen3.8:27b-nvfp4"], true);
        assert_eq!(
            route(&mesh, "qwen3.8:27b-nvfp4@studio", &found),
            Some(("mesh".into(), "qwen3.8:27b-nvfp4@studio".into()))
        );
        assert_eq!(
            discovered_bare_model(&mesh, "qwen3.8:27b-nvfp4", &found),
            BareLocalModel::NeedsQualifiedId(vec!["mesh/qwen3.8:27b-nvfp4@studio".into()])
        );
        assert_eq!(
            discovered_bare_model(&mesh, "gone:7b@studio", &found),
            BareLocalModel::NotServed
        );

        // An operator-named model stays selectable bare under its provider pin
        // even when the endpoint's listing omits it.
        let mut ollama = env_local();
        ollama.vars.insert("OCEAN_PROVIDER".into(), "ollama".into());
        let listed = discovered("ollama", "http://127.0.0.1:11434/v1", &["mimo:9b"]);
        assert_eq!(
            route(&ollama, "pinned:1b", &listed),
            Some(("ollama".into(), "pinned:1b".into()))
        );
        assert_eq!(
            discovered_bare_model(&ollama, "other:1b", &listed),
            BareLocalModel::NotServed
        );
    }

    #[test]
    fn a_bare_id_is_never_pinned_where_a_turn_with_that_id_would_not_run() {
        let name = "qwen4-uncensored:35b-a3b-q4km";
        let qualified = |ids: &[&str]| {
            BareLocalModel::NeedsQualifiedId(ids.iter().map(|id| (*id).to_string()).collect())
        };
        // Two peers serve it and the bare id routes to neither.
        let peers = "studio=http://100.64.0.7:11434/v1,studio-fast=http://100.64.0.7:8001/v1";
        let mut found = mesh_found(&[name], true);
        found.push(DiscoveredLocalModels {
            base_url: "http://100.64.0.7:8001/v1".into(),
            ..found[0].clone()
        });
        let mesh = env(&[(MESH_PEERS_ENV, peers)]);
        assert_eq!(
            discovered_bare_model(&mesh, name, &found),
            qualified(&[
                "mesh/qwen4-uncensored:35b-a3b-q4km@studio",
                "mesh/qwen4-uncensored:35b-a3b-q4km@studio-fast",
            ])
        );

        // The seat's own endpoint is where the bare id runs, whatever the
        // peers also serve.
        let mut seat = studio_seat_env();
        seat.vars.insert(MESH_PEERS_ENV.into(), peers.into());
        found.extend(discovered("openai-compatible", STUDIO_OLLAMA, &[name]));
        assert_eq!(
            discovered_bare_model(&seat, name, &found),
            BareLocalModel::Route(catalog_model(&format!("openai-compatible/{name}")).unwrap())
        );

        // A hosted provider pin sends the bare id to that provider, and a
        // hosted alias keeps its hosted route: neither is pinned on the local
        // endpoint that happens to list the same name.
        let local = discovered("openai-compatible", STUDIO_OLLAMA, &[name, "sonnet"]);
        let mut hosted = studio_seat_env();
        hosted
            .vars
            .insert("OCEAN_PROVIDER".into(), "anthropic".into());
        assert_eq!(
            discovered_bare_model(&hosted, name, &local),
            qualified(&["openai-compatible/qwen4-uncensored:35b-a3b-q4km"])
        );
        let mut unpinned = studio_seat_env();
        unpinned.vars.remove("OCEAN_PROVIDER");
        assert_eq!(
            discovered_bare_model(&unpinned, "sonnet", &local),
            qualified(&["openai-compatible/sonnet"])
        );
    }

    #[test]
    fn local_selection_check_rejects_only_what_a_live_endpoint_does_not_serve() {
        let env = studio_seat_env();
        let found = discovered(
            "openai-compatible",
            STUDIO_OLLAMA,
            &["qwen3.8:27b-nvfp4", "hf.co/Org/Model:Q4"],
        );
        for served in [
            "qwen3.8:27b-nvfp4",
            "openai-compatible/qwen3.8:27b-nvfp4",
            "openai-compatible/hf.co/Org/Model:Q4",
        ] {
            assert_eq!(
                check_local_selection(&env, served, &found),
                LocalSelectionCheck::Served,
                "{served}"
            );
        }
        // An embedding model, a typo, and a hosted id the ambient pin would
        // send to the local endpoint are all absent from the discovered list.
        for missing in [
            "embeddinggemma-2:740m",
            "definitely-not-a-model",
            "gpt-4o",
            "openai-compatible/nope",
        ] {
            assert!(
                matches!(
                    check_local_selection(&env, missing, &found),
                    LocalSelectionCheck::NotServed { .. }
                ),
                "{missing}"
            );
        }
        // Explicit hosted routes and unresolvable ids are the resolver's call.
        assert_eq!(
            check_local_selection(&env, "openai/gpt-4o", &found),
            LocalSelectionCheck::NotLocal
        );
        assert_eq!(
            check_local_selection(&env, "bad provider/x y", &found),
            LocalSelectionCheck::NotLocal
        );
        // An endpoint with no usable list cannot veto a selection.
        assert_eq!(
            check_local_selection(&env, "definitely-not-a-model", &[]),
            LocalSelectionCheck::Unverified
        );

        // Operator-named local models stay selectable even when undiscovered.
        let local = env_local();
        let ollama = discovered("ollama", "http://127.0.0.1:11434/v1", &["mimo:9b"]);
        assert_eq!(
            check_local_selection(&local, "ollama/mimo:9b", &ollama),
            LocalSelectionCheck::Served
        );
        assert_eq!(
            check_local_selection(&local, "ollama/pinned:1b", &ollama),
            LocalSelectionCheck::Served
        );
        assert!(matches!(
            check_local_selection(&local, "ollama/other:1b", &ollama),
            LocalSelectionCheck::NotServed { .. }
        ));
        assert_eq!(
            check_local_selection(&local, "deepseek-v4-pro", &ollama),
            LocalSelectionCheck::NotLocal
        );
    }

    #[test]
    fn openai_routes_are_not_ready_on_a_compatible_endpoint_placeholder_key() {
        let ready_openai = |env: &ProviderEnv| {
            let models = known_models_with_readiness(env);
            let legacy = models
                .iter()
                .filter(|model| model.model.provider == "openai")
                .map(|model| (model.ready, model.credential_source.is_some()))
                .collect::<Vec<_>>();
            let routes = model_routes_with_readiness(env)
                .into_iter()
                .filter(|route| route.provider == "openai")
                .map(|route| route.ready)
                .collect::<Vec<_>>();
            assert!(!legacy.is_empty() && !routes.is_empty());
            (legacy, routes)
        };

        // A real OpenAI key with no override: ready, as before.
        let (legacy, routes) = ready_openai(&env(&[("OPENAI_API_KEY", "sk-real")]));
        assert!(legacy.iter().all(|entry| *entry == (true, true)));
        assert!(routes.iter().all(|ready| *ready));

        // The Studio seat shape: the key is the local endpoint's placeholder.
        let (legacy, routes) = ready_openai(&studio_seat_env());
        assert!(legacy.iter().all(|entry| *entry == (false, false)));
        assert!(routes.iter().all(|ready| !*ready));

        // An override that still names api.openai.com changes nothing.
        let (legacy, routes) = ready_openai(&env(&[
            ("OPENAI_API_KEY", "sk-real"),
            ("OCEAN_OPENAI_BASE_URL", "https://api.openai.com/v1"),
        ]));
        assert!(legacy.iter().all(|entry| *entry == (true, true)));
        assert!(routes.iter().all(|ready| *ready));
    }

    #[test]
    fn configured_local_routes_keep_exact_wire_ids_and_never_fail_over() {
        let mut env = env(&[
            ("OCEAN_PROVIDER", "openai"),
            ("OPENAI_API_KEY", "synthetic-key"),
            (
                "OCEAN_OLLAMA_MODELS",
                " hf.co/Owner/Model:Q4_K_M, , hf.co/Owner/Model:Q4_K_M",
            ),
            ("OCEAN_LLAMA_CPP_MODELS", "Seat_C"),
            ("OCEAN_LLAMA_CPP_BASE_URL", "http://127.0.0.1:8103/v1"),
        ]);
        let routes: Vec<_> = model_routes_with_readiness(&env)
            .into_iter()
            .filter(|route| matches!(route.provider.as_str(), "ollama" | "llama-cpp"))
            .collect();
        assert_eq!(routes.len(), 2);
        for (route, url) in routes
            .iter()
            .zip(["http://127.0.0.1:11434/v1", "http://127.0.0.1:8103/v1"])
        {
            assert!(route.ready);
            assert_eq!(catalog_model(&route.id).unwrap().id, route.model_id);
            env.vars.insert("OCEAN_MODEL".into(), route.id.clone());
            let config = resolve_provider_config(&env).unwrap();
            assert_eq!(config.selection.provider.as_str(), route.provider);
            assert_eq!(config.selection.model, route.model_id);
            assert_eq!(config.selection.base_url, url);
            assert!(config.credential.is_none());
            assert!(fallback_candidates(&env, &config.selection.provider).is_empty());
        }
    }

    #[test]
    fn local_context_overrides_are_scoped_to_exact_routes() {
        let mut env = env(&[
            ("OCEAN_OPENAI_BASE_URL", "http://127.0.0.1:11434/v1"),
            (
                "OCEAN_LOCAL_CONTEXT_WINDOWS",
                r#"{"ollama/Qwen:tag":1048576,"openai-compatible/qwen:tag":262144,"llama-cpp/seatC":32768,"ollama/bad":2048}"#,
            ),
        ]);
        for (model, window, output) in [
            ("ollama/Qwen:tag", 1_048_576, 2_048),
            ("llama-cpp/seatC", 32_768, 2_048),
            ("qwen:tag", 262_144, 16_384),
            ("ollama/Qwen:other", 16_384, 2_048),
            ("ollama/bad", 16_384, 2_048),
        ] {
            env.vars.insert("OCEAN_MODEL".into(), model.into());
            let route = resolve_model_selection(&env).unwrap();
            assert_eq!(route.context_window, window, "{model}");
            assert_eq!(route.max_output_tokens, output, "{model}");
        }
        env.vars.insert("OCEAN_MODEL".into(), "qwen:tag".into());
        env.vars
            .insert("OCEAN_PROVIDER".into(), "openai-compatible".into());
        assert_eq!(
            resolve_model_selection(&env).unwrap().context_window,
            262_144
        );

        env.vars
            .insert("OCEAN_LOCAL_CONTEXT_WINDOWS".into(), "{".into());
        assert_eq!(
            resolve_model_selection(&env).unwrap().context_window,
            128_000
        );
    }

    fn with_codex_cache<R>(body: Option<&str>, f: impl FnOnce() -> R) -> R {
        let dir = tempfile::tempdir().unwrap();
        if let Some(body) = body {
            std::fs::write(dir.path().join("models_cache.json"), body).unwrap();
        }
        TEST_CODEX_HOME.with(|c| *c.borrow_mut() = Some(dir.path().to_path_buf()));
        let out = f();
        TEST_CODEX_HOME.with(|c| *c.borrow_mut() = None);
        out
    }

    #[test]
    fn the_codex_catalog_is_parsed_once_until_it_changes() {
        let parses = || CODEX_CACHE_PARSES.with(std::cell::Cell::get);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models_cache.json");
        std::fs::write(&path, r#"{"models":[{"slug":"gpt-7-test"}]}"#).unwrap();
        TEST_CODEX_HOME.with(|c| *c.borrow_mut() = Some(dir.path().to_path_buf()));
        let before = parses();
        let routes = model_routes();
        model_routes();
        catalog_model("openai-codex/gpt-7-test");
        assert!(routes.len() > 10);
        assert_eq!(
            parses() - before,
            1,
            "every catalog lookup reuses one parse of an unchanged file"
        );

        std::fs::write(
            &path,
            r#"{"models":[{"slug":"gpt-7-test"},{"slug":"gpt-7-next"}]}"#,
        )
        .unwrap();
        let slugs: Vec<_> = discovered_codex_models()
            .iter()
            .map(|found| found.slug.clone())
            .collect();
        assert_eq!(
            slugs,
            ["gpt-7-test", "gpt-7-next"],
            "a changed file is read again"
        );
        assert_eq!(parses() - before, 2);
        TEST_CODEX_HOME.with(|c| *c.borrow_mut() = None);
    }

    fn codex_ids() -> Vec<String> {
        known_models()
            .into_iter()
            .filter(|m| m.provider == "openai-codex")
            .map(|m| m.id)
            .collect()
    }

    #[test]
    fn catalog_labels_preserve_variants_and_qualified_routes() {
        with_codex_cache(None, || {
            let routes = model_routes();
            for model in known_models() {
                assert_eq!(model_display_label(&model.label), model.label);
            }
            for route in &routes {
                assert_eq!(route.id, format!("{}/{}", route.provider, route.model_id));
                assert_eq!(model_display_label(&route.label), route.label);
            }
            for (id, label) in [
                ("grok/grok-4.7-build-fast", "Grok 4.7 Build Fast"),
                ("xai/grok-4.7", "Grok 4.7"),
                ("cursor/auto", "Cursor"),
                ("antigravity/auto", "Antigravity"),
                ("deepseek/deepseek-flash", "DeepSeek V4.1 Flash"),
                ("openai-codex/codex-auto-review", "Codex Auto Review"),
                ("openai-codex/gpt-6.1-sol", "GPT-6.1 Sol"),
                ("openai/gpt-6.1-sol", "GPT-6.1 Sol"),
                ("openai-chatgpt/gpt-6.1-sol", "GPT-6.1 Sol"),
                ("claude-code/claude-opus-5-5", "Claude Opus 5.5"),
                ("anthropic/claude-opus-5-5", "Claude Opus 5.5"),
                ("minimax/MiniMax-M3.1-Flash", "MiniMax M3.1 Flash"),
                ("kimi-coding/k3.1-pro-highspeed", "Kimi K3.1 Pro Highspeed"),
                ("kimi-coding/kimi-for-coding", "Kimi K2.8 Preview"),
                (
                    "kimi-coding/kimi-for-coding-highspeed",
                    "Kimi K2.7 Code Highspeed",
                ),
                ("kimi/kimi-k3.1-pro-highspeed", "Kimi K3.1 Pro Highspeed"),
                ("glm/glm-5.3-flash", "GLM 5.3 Flash"),
                ("google/gemini-4-neon", "Gemini 4 Neon"),
            ] {
                let route = routes
                    .iter()
                    .find(|r| r.id == id)
                    .unwrap_or_else(|| panic!("missing {id}"));
                assert_eq!(route.label, label, "{id}");
            }
        });
    }

    #[test]
    fn codex_cache_adds_unknown_model_with_limits_and_efforts() {
        let cache = r#"{"models":[{"slug":"gpt-9-test","display_name":"GPT-9 Test (Codex)",
            "visibility":"hide","context_window":300000,
            "supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"},
            {"effort":"high"},{"effort":"ultra"}]},
            {"slug":"gpt-5.2","supported_reasoning_levels":["low","high","max"]}]}"#;
        with_codex_cache(Some(cache), || {
            let added = known_models()
                .into_iter()
                .find(|m| m.id == "gpt-9-test")
                .expect("discovered model advertised");
            assert_eq!(added.provider, "openai-codex");
            assert_eq!(added.label, "GPT-9 Test");
            for spec in ["gpt-9-test", "openai-codex/gpt-9-test", "codex/gpt-9-test"] {
                let sel = resolve_model_selection(&env(&[("OCEAN_MODEL", spec)])).unwrap();
                assert_eq!(sel.provider, ProviderId::OpenAiCodex);
                assert_eq!(sel.model, "gpt-9-test");
                assert_eq!(sel.context_window, 300_000);
            }
            assert_eq!(
                model_effort_levels("gpt-9-test"),
                &["low", "medium", "high"]
            );
            // The encoder sends `xhigh` for `max` here, so it is no choice.
            assert_eq!(model_effort_levels("gpt-5.2"), &["low", "high"]);
        });
    }

    #[test]
    fn codex_cache_known_slug_keeps_hardcoded_limits_without_duplicates() {
        let cache = r#"{"models":[{"slug":"gpt-6.2-sol","display_name":"X",
            "context_window":1,"supported_reasoning_levels":[{"effort":"low"}]}]}"#;
        with_codex_cache(Some(cache), || {
            assert_eq!(
                codex_ids().iter().filter(|id| *id == "gpt-6.2-sol").count(),
                1
            );
            let sel = resolve_model_selection(&env(&[("OCEAN_MODEL", "gpt-6.2-sol")])).unwrap();
            assert_eq!(sel.context_window, 500_000);
            assert_eq!(
                model_effort_levels("gpt-6.2-sol"),
                &["low", "medium", "high", "xhigh", "max"]
            );
        });
    }

    #[test]
    fn codex_cache_bad_input_leaves_static_catalog() {
        let baseline = with_codex_cache(None, codex_ids);
        let long = format!(r#"{{"models":[{{"slug":"{}"}}]}}"#, "a".repeat(65));
        let bad = [
            "not json".to_string(),
            "{}".to_string(),
            r#"{"models":[]}"#.to_string(),
            r#"{"models":[{"slug":""},{"slug":"a/b"},{"slug":"a b"},{"slug":"Up"},{"slug":5}]}"#
                .to_string(),
            long,
        ];
        for body in bad {
            assert_eq!(with_codex_cache(Some(&body), codex_ids), baseline, "{body}");
        }
    }

    #[test]
    fn codex_cache_is_capped_at_fifty_models() {
        let models: Vec<String> = (0..80)
            .map(|i| format!(r#"{{"slug":"gpt-x-{i}"}}"#))
            .collect();
        let cache = format!(r#"{{"models":[{}]}}"#, models.join(","));
        let baseline = with_codex_cache(None, codex_ids);
        let ids = with_codex_cache(Some(&cache), codex_ids);
        assert_eq!(ids.len(), baseline.len() + 50);
    }

    #[test]
    fn known_models_id_equals_resolved_model() {
        // The ACP invariant (OCEAN-369 Codex follow-up): ocean-acp advertises
        // mode ids from KnownModel.id but sets the *selected* mode from the
        // resolver's current.model. If those diverge for any model, the selected
        // mode id isn't in the advertised list and Zed/ACP pickers break. So
        // every advertised id must satisfy resolve_model_selection(id).model == id.
        // This is exactly what would have caught the lowercase `minimax-m2` id vs
        // the API-cased `MiniMax-M2` the resolver returns.
        let models = known_models();
        assert_eq!(
            models
                .iter()
                .filter(|model| model.provider == "openai-codex")
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            [
                "gpt-6.3-astra",
                "gpt-6.2-sol",
                "gpt-6.2-astra",
                "gpt-6.1-sol",
                "gpt-6.1-terra",
                "gpt-6-sol",
                "gpt-6-luna",
                "gpt-6-astra",
                "gpt-5.6-luna",
                "gpt-reserve",
                "codex-auto-review",
            ]
        );
        for known in models {
            let spec = if known.provider == "antigravity" {
                format!("{}/{}", known.provider, known.id)
            } else {
                known.id.clone()
            };
            let selection = resolve_model_selection(&env(&[("OCEAN_MODEL", &spec)]))
                .unwrap_or_else(|e| panic!("known model {spec:?} is not routable: {e}"));
            assert_eq!(selection.provider.as_str(), known.provider, "{spec}");
            assert_eq!(
                selection.model, known.id,
                "known_models() id {:?} != resolve_model_selection's current.model {:?} \
                 — ACP would advertise {:?} but select {:?}, breaking the picker",
                known.id, selection.model, known.id, selection.model,
            );
        }
    }

    #[test]
    fn persisted_provider_model_route_resolves_to_the_same_selection() {
        let mut specs: Vec<String> = model_routes().into_iter().map(|r| r.id).collect();
        specs.extend(known_models().into_iter().map(|m| m.id));
        let mut bad = Vec::new();
        for spec in specs {
            let Ok(sel) = resolve_model_selection(&env(&[("OCEAN_MODEL", spec.as_str())])) else {
                continue;
            };
            let persisted = format!("{}/{}", sel.provider.as_str(), sel.model);
            match resolve_model_selection(&env(&[("OCEAN_MODEL", persisted.as_str())])) {
                Ok(again) if again.provider == sel.provider && again.model == sel.model => {}
                other => bad.push(format!(
                    "{spec} -> {persisted} -> {:?}",
                    other.map(|s| (s.provider, s.model))
                )),
            }
        }
        assert!(
            bad.is_empty(),
            "persisted last_model routes failed to resolve back:\n{}",
            bad.join("\n")
        );
    }

    #[test]
    fn qualified_chatgpt_plan_route_overrides_ambient_provider() {
        let route = "openai-chatgpt/gpt-6-astra";
        let selection = resolve_model_selection(&env(&[
            ("OCEAN_MODEL", route),
            ("OCEAN_PROVIDER", "openai"),
        ]))
        .unwrap();
        assert_eq!(selection.provider, ProviderId::OpenAiChatGpt);
        assert_eq!(selection.model, "gpt-6-astra");
        assert_eq!(selection.base_url, OPENAI_BASE_URL);
        assert!(model_routes().iter().any(|candidate| candidate.id == route));
    }

    #[test]
    fn dynamically_listed_chatgpt_plan_slug_is_routable_without_static_catalog_entry() {
        let selection = resolve_model_selection(&env(&[
            ("OCEAN_MODEL", "openai-chatgpt/gpt-next-preview"),
            ("OCEAN_PROVIDER", "openai-codex"),
        ]))
        .unwrap();
        assert_eq!(selection.provider, ProviderId::OpenAiChatGpt);
        assert_eq!(selection.model, "gpt-next-preview");
        assert_eq!(selection.base_url, OPENAI_BASE_URL);
        // Session create/config PATCH and `model_spec` validate through
        // `catalog_model`; a dynamically listed slug must stay on its route.
        let known = catalog_model("openai-chatgpt/gpt-next-preview").unwrap();
        assert_eq!(known.provider, "openai-chatgpt");
        assert_eq!(known.id, "gpt-next-preview");
        assert!(catalog_model("openai-chatgpt/../openai").is_none());
        assert!(catalog_model("openai-chatgpt/").is_none());
        assert!(!model_routes()
            .iter()
            .any(|route| route.id == "openai-chatgpt/gpt-next-preview"));
    }

    #[test]
    fn remembered_refusals_project_catalog_readiness_and_filter_fallbacks() {
        let dir = tempfile::tempdir().unwrap();
        let mut env = env(&[
            ("OCEAN_CONFIG_DIR", dir.path().to_str().unwrap()),
            ("OCEAN_GLM_API_KEY", "first"),
            ("DEEPSEEK_API_KEY", "alternate"),
            (ENV_PROVIDER_FALLBACK, "zhipu/glm-5.4,glm-5.3,deepseek"),
            ("OCEAN_MODEL", "glm-5.4"),
            ("PATH", ""),
            ("HOME", dir.path().to_str().unwrap()),
        ]);
        let catalog = |env: &ProviderEnv| {
            let models = known_models_with_readiness(env)
                .into_iter()
                .filter(|row| row.model.provider == "glm")
                .map(|row| serde_json::to_value(row).unwrap());
            let routes = model_routes_with_readiness(env)
                .into_iter()
                .filter(|row| row.provider == "glm")
                .map(|row| serde_json::to_value(row).unwrap());
            models.chain(routes).collect::<Vec<_>>()
        };
        let fallback = |env: &ProviderEnv| {
            fallback_candidates(env, &ProviderId::OpenAi)
                .into_iter()
                .map(|config| config.selection.model)
                .collect::<Vec<_>>()
        };
        let assert_ready = |row: &serde_json::Value| {
            assert_eq!(row["ready"], true);
            assert!(row.get("unready_reason").is_none());
            assert!(row.get("ready_again_at").is_none());
        };
        let baseline = catalog(&env);
        assert!(baseline.len() > 2);
        baseline.iter().for_each(assert_ready);
        assert_eq!(fallback(&env), ["glm-5.4", "deepseek-flash"]);

        let store = RefusalStore::in_config_dir(dir.path());
        let config = resolve_provider_config(&env).unwrap();
        let account = account_key(
            &ProviderId::Glm,
            config.credential.as_ref().map(|c| &c.secret),
        );
        let now = unix_epoch_secs();
        let write = |model, expiry| {
            store
                .record(
                    &account,
                    model,
                    Some(RefusalObservation {
                        reason: UnreadyReason::NoBalance,
                        ready_again_at: Some(expiry),
                    }),
                    now,
                )
                .unwrap()
        };
        write(None, now + 60);
        for row in catalog(&env) {
            assert_eq!(row["ready"], false);
            assert_eq!(row["unready_reason"], "no_balance");
            assert_eq!(row["ready_again_at"], now + 60);
        }
        assert!(config.readiness().ok);
        assert!(!config.readiness_with_refusals(&store.projection()).ok);
        assert_eq!(fallback(&env), ["deepseek-flash"]);

        env.vars
            .insert("OCEAN_GLM_API_KEY".into(), "rotated".into());
        assert_eq!(catalog(&env), baseline);
        env.vars.insert("OCEAN_GLM_API_KEY".into(), "first".into());

        store.record(&account, None, None, now).unwrap();
        assert_eq!(catalog(&env), baseline);
        write(Some("glm-5.4"), now + 60);
        for row in catalog(&env) {
            if row["id"].as_str().unwrap().ends_with("glm-5.4") {
                assert_eq!(row["ready"], false);
                assert_eq!(row["unready_reason"], "no_balance");
            } else {
                assert_ready(&row);
            }
        }
        assert_eq!(fallback(&env), ["glm-5.3", "deepseek-flash"]);
        write(Some("glm-5.4"), now);
        assert_eq!(catalog(&env), baseline);
        assert_eq!(fallback(&env), ["glm-5.4", "deepseek-flash"]);
    }

    // ---- Fallback / failover (OCEAN-275) ----------------------------------

    #[test]
    fn fallback_picks_a_ready_alternate_when_primary_provider_is_degraded() {
        // Primary = deepseek (its key is intentionally absent → degraded), but a
        // Claude Code OAuth bearer IS present. The default order leads with
        // claude-sonnet-5 (now ClaudeCode), so the first ready alternate must be
        // ClaudeCode.
        let e = env(&[
            ("OCEAN_MODEL", "deepseek-v4-pro"),
            ("CLAUDE_CODE_ACCESS_TOKEN", "cc-bearer"),
        ]);
        let alt = resolve_fallback_config(&e, &ProviderId::DeepSeek)
            .expect("a ready claude-code alternate should be found");
        assert_eq!(alt.selection.provider, ProviderId::ClaudeCode);
        assert!(alt.readiness().ok);
        assert!(alt.credential.is_some());
    }

    #[test]
    fn google_fallback_uses_hydrogen() {
        let e = env(&[("GEMINI_API_KEY", "gemini-secret")]);
        let fallback = resolve_fallback_config(&e, &ProviderId::DeepSeek).unwrap();
        assert_eq!(fallback.selection.provider, ProviderId::Google);
        assert_eq!(fallback.selection.model, "gemini-4-hydrogen");
    }

    #[test]
    fn fallback_is_empty_when_every_alternate_is_degraded() {
        // Only the deepseek key is set, and deepseek is the excluded primary, so
        // no *alternate* provider has a credential → no failover target. This is
        // the "all providers degraded → clear error" precondition the agent layer
        // turns into an explicit error rather than a silent hang.
        let e = env(&[
            ("OCEAN_MODEL", "deepseek-v4-pro"),
            ("OCEAN_DEEPSEEK_API_KEY", "ds-secret"),
        ]);
        assert!(resolve_fallback_config(&e, &ProviderId::DeepSeek).is_none());
        assert!(fallback_candidates(&e, &ProviderId::DeepSeek).is_empty());
    }

    #[test]
    fn fallback_never_routes_back_to_the_excluded_primary() {
        // Claude Code bearer present; if the primary is ALSO ClaudeCode, the
        // claude entry must be excluded — failing over to the provider that just
        // failed is pointless. With no other key set, there's no alternate at all.
        let e = env(&[
            ("OCEAN_MODEL", "claude-opus-4-7"),
            ("CLAUDE_CODE_ACCESS_TOKEN", "cc-bearer"),
        ]);
        let alt = resolve_fallback_config(&e, &ProviderId::ClaudeCode);
        assert!(
            alt.is_none(),
            "claude-code is the primary; it must not be its own fallback"
        );
    }

    #[test]
    fn fallback_dedupes_by_provider_and_honors_priority_order() {
        // Both deepseek and Claude Code bearers present. Primary = google
        // (degraded). Default order is claude-code, then codex, then deepseek…
        // → the first ready alternate is ClaudeCode, and the candidate list holds
        // at most one entry per provider.
        let e = env(&[
            ("OCEAN_MODEL", "gemini-4-hydrogen"),
            ("CLAUDE_CODE_ACCESS_TOKEN", "cc-bearer"),
            ("OCEAN_DEEPSEEK_API_KEY", "ds-secret"),
        ]);
        let candidates = fallback_candidates(&e, &ProviderId::Google);
        assert_eq!(
            candidates.first().map(|c| c.selection.provider.clone()),
            Some(ProviderId::ClaudeCode),
            "highest-priority ready alternate should be first"
        );
        // deepseek is also ready and must appear, exactly once.
        let providers: Vec<_> = candidates.iter().map(|c| &c.selection.provider).collect();
        assert!(providers.contains(&&ProviderId::DeepSeek));
        let deepseek_count = providers
            .iter()
            .filter(|p| ***p == ProviderId::DeepSeek)
            .count();
        assert_eq!(deepseek_count, 1, "no duplicate provider entries");
    }

    #[test]
    fn env_override_reorders_and_restricts_the_fallback_list() {
        // Operator pins the order to deepseek-first. Both deepseek and anthropic
        // are ready; primary = google. The override must put deepseek first even
        // though the default order leads with anthropic.
        let e = env(&[
            ("OCEAN_MODEL", "gemini-4-hydrogen"),
            (
                "OCEAN_PROVIDER_FALLBACK",
                "deepseek-v4-pro, claude-opus-4-7",
            ),
            ("ANTHROPIC_API_KEY", "sk-ant"),
            ("OCEAN_DEEPSEEK_API_KEY", "ds-secret"),
        ]);
        let alt = resolve_fallback_config(&e, &ProviderId::Google).unwrap();
        assert_eq!(alt.selection.provider, ProviderId::DeepSeek);
        assert_eq!(alt.selection.model, "deepseek-v4-pro");
    }

    #[test]
    fn every_default_fallback_resolves_to_its_intended_provider() {
        // A retired id here silently drops that provider from failover or, worse,
        // routes a failed turn to a model the account cannot use.
        let expected = [
            ProviderId::ClaudeCode,
            ProviderId::OpenAiCodex,
            ProviderId::DeepSeek,
            ProviderId::Google,
            ProviderId::Kimi,
            ProviderId::MiniMax,
        ];
        assert_eq!(DEFAULT_FALLBACK_ORDER.len(), expected.len());
        let menu = known_models();
        for (id, provider) in DEFAULT_FALLBACK_ORDER.iter().zip(expected) {
            assert_eq!(select(&[("OCEAN_MODEL", id)]).provider, provider, "{id}");
            assert!(menu.iter().any(|model| model.id == *id), "{id}");
        }
        // Nobody asked for the model that costs five times as much.
        assert!(!DEFAULT_FALLBACK_ORDER.contains(&"deepseek-v4-pro"));
    }

    #[test]
    fn blank_env_override_falls_back_to_the_default_order() {
        // An exported-but-empty override must not silently disable failover; it
        // falls back to the default order (claude-code-first here).
        let e = env(&[
            ("OCEAN_MODEL", "deepseek-v4-pro"),
            ("OCEAN_PROVIDER_FALLBACK", "  , ,"),
            ("CLAUDE_CODE_ACCESS_TOKEN", "cc-bearer"),
        ]);
        let alt = resolve_fallback_config(&e, &ProviderId::DeepSeek).unwrap();
        assert_eq!(alt.selection.provider, ProviderId::ClaudeCode);
    }

    #[test]
    fn unknown_fallback_entries_are_skipped_not_fatal() {
        // A typo'd alias in the override is skipped; the next valid+ready entry
        // still wins.
        let e = env(&[
            ("OCEAN_MODEL", "gemini-4-hydrogen"),
            ("OCEAN_PROVIDER_FALLBACK", "not-a-model, claude-opus-4-7"),
            ("CLAUDE_CODE_ACCESS_TOKEN", "cc-bearer"),
        ]);
        let alt = resolve_fallback_config(&e, &ProviderId::Google).unwrap();
        assert_eq!(alt.selection.provider, ProviderId::ClaudeCode);
    }

    #[test]
    fn fallback_order_treats_unset_empty_and_blank_as_default() {
        // Unset, empty and all-comma overrides must yield the default order:
        // an exported-but-blank var can never silently disable failover.
        let default: Vec<String> = DEFAULT_FALLBACK_ORDER
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(fallback_order(&env(&[])), default, "unset");
        assert_eq!(
            fallback_order(&env(&[("OCEAN_PROVIDER_FALLBACK", "")])),
            default,
            "empty"
        );
        assert_eq!(
            fallback_order(&env(&[("OCEAN_PROVIDER_FALLBACK", " , ,")])),
            default,
            "all commas"
        );
        // Set and non-blank: entries are trimmed and empties dropped.
        let e = env(&[
            ("OCEAN_MODEL", "deepseek-v4-pro"),
            ("OCEAN_PROVIDER_FALLBACK", " a , ,b "),
        ]);
        assert_eq!(fallback_order(&e), vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn is_local_provider_covers_only_ollama_llamacpp_and_mesh() {
        // Local engines keep their session history on the operator's machines,
        // so a failed local route never fails over to a hosted model.
        for local in [ProviderId::Ollama, ProviderId::LlamaCpp, ProviderId::Mesh] {
            assert!(is_local_provider(&local), "{local:?}");
        }
        for hosted in [ProviderId::ClaudeCode, ProviderId::DeepSeek] {
            assert!(!is_local_provider(&hosted), "{hosted:?}");
        }
    }
    // ---- GLM provider (Zhipu AI) -----------------------------------------

    #[test]
    fn glm_routes_and_resolves_zhipuai_credential() {
        // GLM routes through a new OpenAI-compatible provider and resolves a
        // credential from any of the Zhipu/GLM env names (ZHIPUAI_API_KEY here).
        let config = resolve_provider_config(&env(&[
            ("OCEAN_MODEL", "glm-4.6"),
            ("ZHIPUAI_API_KEY", "glm-secret"),
        ]))
        .unwrap();
        assert_eq!(config.selection.provider, ProviderId::Glm);
        assert_eq!(config.selection.model, "glm-4.6");
        assert_eq!(config.selection.base_url, GLM_BASE_URL);
        let credential = config
            .credential
            .as_ref()
            .expect("ZHIPUAI_API_KEY should resolve a GLM credential");
        assert_eq!(credential.secret.expose(), "glm-secret");
        assert_eq!(credential.kind, CredentialKind::ApiKey);
        assert!(config.readiness().ok);
    }

    #[test]
    fn glm_default_base_is_the_zai_coding_plan() {
        // The default GLM base targets the Z.AI coding plan (OpenAI-compatible
        // chat-completions), not the legacy bigmodel open platform. Asserted
        // literally so a future const edit can't silently drift the default,
        // and a blank OCEAN_GLM_BASE_URL is treated as unset (can't yield an
        // empty base).
        assert_eq!(GLM_BASE_URL, "https://api.z.ai/api/coding/paas/v4");
        let selection = resolve_model_selection(&env(&[("OCEAN_MODEL", "glm-4.6")])).unwrap();
        assert_eq!(selection.provider, ProviderId::Glm);
        assert_eq!(selection.base_url, "https://api.z.ai/api/coding/paas/v4");
        let blank = resolve_model_selection(&env(&[
            ("OCEAN_MODEL", "glm-4.6"),
            ("OCEAN_GLM_BASE_URL", "   "),
        ]))
        .unwrap();
        assert_eq!(
            blank.base_url, "https://api.z.ai/api/coding/paas/v4",
            "a blank override must fall back to the default base"
        );
    }

    #[test]
    fn ocean_glm_base_url_override_wins_on_every_glm_route() {
        // A non-empty override must win on both the known-id path
        // (resolve_model_selection) and the explicit-provider path
        // (model_for_explicit_provider via OCEAN_PROVIDER), mirroring how
        // OCEAN_OPENAI_BASE_URL threads through resolution.
        const ZHIPU_CODING: &str = "https://open.bigmodel.cn/api/coding/paas/v4";
        let known = resolve_model_selection(&env(&[
            ("OCEAN_MODEL", "glm-4.5"),
            ("OCEAN_GLM_BASE_URL", ZHIPU_CODING),
        ]))
        .unwrap();
        assert_eq!(known.base_url, ZHIPU_CODING);
        let explicit = resolve_model_selection(&env(&[
            ("OCEAN_PROVIDER", "glm"),
            ("OCEAN_MODEL", "glm-4.5"),
            ("OCEAN_GLM_BASE_URL", ZHIPU_CODING),
        ]))
        .unwrap();
        assert_eq!(explicit.provider, ProviderId::Glm);
        assert_eq!(explicit.base_url, ZHIPU_CODING);
        // The zhipu/zhipuai synonyms hit the same explicit arm and the same
        // override.
        let synonym = resolve_model_selection(&env(&[
            ("OCEAN_PROVIDER", "zhipuai"),
            ("OCEAN_MODEL", "glm-4.5"),
            ("OCEAN_GLM_BASE_URL", ZHIPU_CODING),
        ]))
        .unwrap();
        assert_eq!(synonym.base_url, ZHIPU_CODING);
    }

    #[test]
    fn zai_api_key_resolves_a_ready_glm_credential() {
        // ZAI_API_KEY is promoted above ZHIPUAI_API_KEY (the default base is
        // now z.ai), so it alone must authenticate a ready GLM config.
        let config = resolve_provider_config(&env(&[
            ("OCEAN_MODEL", "glm-4.6"),
            ("ZAI_API_KEY", "zai-secret"),
        ]))
        .unwrap();
        let credential = config
            .credential
            .as_ref()
            .expect("ZAI_API_KEY should resolve a GLM credential");
        assert_eq!(credential.secret.expose(), "zai-secret");
        assert_eq!(credential.kind, CredentialKind::ApiKey);
        assert_eq!(
            credential.source,
            CredentialSource::Env {
                name: "ZAI_API_KEY".into()
            }
        );
        assert!(config.readiness().ok);
    }

    #[test]
    fn glm_env_order_picks_glm_api_key_over_zai_api_key() {
        // credential_env_names order is OCEAN_GLM_API_KEY, GLM_API_KEY,
        // ZAI_API_KEY, ZHIPUAI_API_KEY, BIGMODEL_API_KEY. When both GLM_API_KEY
        // and ZAI_API_KEY are set, the earlier name wins and is reported as the
        // credential source.
        let config = resolve_provider_config(&env(&[
            ("OCEAN_MODEL", "glm-4.6"),
            ("GLM_API_KEY", "glm-first"),
            ("ZAI_API_KEY", "zai-second"),
        ]))
        .unwrap();
        let credential = config
            .credential
            .as_ref()
            .expect("credential should resolve");
        assert_eq!(credential.secret.expose(), "glm-first");
        assert_eq!(
            credential.source,
            CredentialSource::Env {
                name: "GLM_API_KEY".into()
            }
        );
    }

    // ---- Claude Code provider (Anthropic Messages + OAuth bearer) --------

    #[test]
    fn claude_code_alias_routes_with_oauth() {
        let dir =
            std::env::temp_dir().join(format!("ocean-claude-code-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auth.json");
        fs::write(
            &path,
            r#"{"claude-code":{"type":"oauth","access":"cc-bearer-token","refresh":"rt_cc","expires":9999999999999}}"#,
        )
        .unwrap();

        let config = resolve_provider_config(&ProviderEnv {
            vars: BTreeMap::from([("OCEAN_MODEL".into(), "claude-code-sonnet-5".into())]),
            auth_file: Some(path.clone()),
            codex_auth_file: None,
        })
        .unwrap();
        assert_eq!(config.selection.provider, ProviderId::ClaudeCode);
        assert_eq!(config.selection.model, "claude-sonnet-5");
        assert_eq!(config.selection.base_url, ANTHROPIC_BASE_URL);
        let credential = config
            .credential
            .as_ref()
            .expect("claude-code oauth block should resolve");
        assert_eq!(credential.secret.expose(), "cc-bearer-token");
        assert_eq!(credential.kind, CredentialKind::OAuthBearer);
        assert!(config.readiness().ok);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn listed_antigravity_ids_are_catalog_selections() {
        let known = catalog_model("antigravity/gemini-4-neon-high").expect("listed agy id");
        assert_eq!(
            (known.id.as_str(), known.provider.as_str()),
            ("gemini-4-neon-high", "antigravity")
        );
        assert!(catalog_model("antigravity/").is_none());
        assert!(catalog_model("antigravity/../x").is_none());
    }

    #[test]
    fn claude_code_accepts_anthropic_oauth_block_synonym() {
        let dir =
            std::env::temp_dir().join(format!("ocean-claude-code-syn-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auth.json");
        fs::write(
            &path,
            r#"{"anthropic-oauth":{"type":"oauth","access":"syn-bearer","refresh":"rt","expires":9999999999999}}"#,
        )
        .unwrap();

        let config = resolve_provider_config(&ProviderEnv {
            vars: BTreeMap::from([("OCEAN_MODEL".into(), "claude-code-opus-4-7".into())]),
            auth_file: Some(path.clone()),
            codex_auth_file: None,
        })
        .unwrap();
        assert_eq!(config.selection.provider, ProviderId::ClaudeCode);
        let credential = config
            .credential
            .as_ref()
            .expect("anthropic-oauth synonym should resolve");
        assert_eq!(credential.secret.expose(), "syn-bearer");
        assert_eq!(credential.kind, CredentialKind::OAuthBearer);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_code_env_bearer_token_is_used() {
        // With no auth file, an env bearer token authenticates Claude Code.
        let config = resolve_provider_config(&env(&[
            ("OCEAN_MODEL", "claude-code-sonnet-4-6"),
            ("CLAUDE_CODE_ACCESS_TOKEN", "env-bearer"),
        ]))
        .unwrap();
        let credential = config
            .credential
            .as_ref()
            .expect("env bearer token should resolve");
        assert_eq!(credential.secret.expose(), "env-bearer");
        assert_eq!(credential.kind, CredentialKind::OAuthBearer);
        assert_eq!(
            credential.source,
            CredentialSource::Env {
                name: "CLAUDE_CODE_ACCESS_TOKEN".into()
            }
        );
    }

    // ---- Codex OAuth fallback to Codex CLI auth JSON ---------------------

    #[test]
    fn expired_codex_oauth_ignored_codex_cli_fallback_supplies_token_and_account_id() {
        let dir = std::env::temp_dir().join(format!("ocean-codex-cli-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Ocean auth file carries an EXPIRED openai-codex OAuth block, so it must
        // be ignored in favor of the Codex CLI fallback below.
        let ocean_path = dir.join("auth.json");
        fs::write(
            &ocean_path,
            r#"{"openai-codex":{"type":"oauth","access":"ocean-bearer-expired","refresh":"rt","expires":1,"accountId":"ocean-acct-should-not-win"}}"#,
        )
        .unwrap();

        // Codex CLI auth JSON (the shape the Codex CLI writes), pointed at by
        // OCEAN_CODEX_AUTH_FILE (modeled here via ProviderEnv.codex_auth_file).
        let cli_path = dir.join("codex-auth.json");
        fs::write(
            &cli_path,
            r#"{"tokens":{"access_token":"cli-token","account_id":"cli-acct-456"}}"#,
        )
        .unwrap();

        let config = resolve_provider_config(&ProviderEnv {
            vars: BTreeMap::from([("OCEAN_MODEL".into(), "gpt-5.4".into())]),
            auth_file: Some(ocean_path.clone()),
            codex_auth_file: Some(cli_path.clone()),
        })
        .unwrap();
        assert_eq!(config.selection.provider, ProviderId::OpenAiCodex);
        let credential = config
            .credential
            .as_ref()
            .expect("codex cli fallback should resolve a credential");
        assert_eq!(credential.secret.expose(), "cli-token");
        assert_eq!(credential.kind, CredentialKind::OAuthBearer);
        assert_eq!(
            credential.source,
            CredentialSource::CodexCliAuthFile {
                path: cli_path.display().to_string()
            }
        );
        // account id must come from the SAME source as the token (CLI fallback).
        assert_eq!(config.account_id.as_deref(), Some("cli-acct-456"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn credential_origin_tracks_runtime_env_file_and_native_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let auth = dir.path().join("ocean-auth.json");
        let native = dir.path().join(".credentials.json");
        let codex = dir.path().join("codex-auth.json");
        let future_ms = (unix_epoch_secs() + 3600) * 1000;
        fs::write(&auth, serde_json::json!({"claude-code":{"type":"oauth","access":"synthetic-ocean","expires":future_ms}, "openai-codex":{"type":"oauth","access":"synthetic-ocean","expires":future_ms}}).to_string()).unwrap();
        fs::write(&native, serde_json::json!({"claudeAiOauth":{"accessToken":"synthetic-native","expiresAt":future_ms,"scopes":["user:inference"]}}).to_string()).unwrap();
        fs::write(&codex, r#"{"tokens":{"access_token":"synthetic-codex"}}"#).unwrap();
        let mut env = ProviderEnv {
            auth_file: Some(auth.clone()),
            codex_auth_file: Some(codex),
            vars: BTreeMap::from([
                ("CLAUDE_CONFIG_DIR".into(), dir.path().display().to_string()),
                ("CLAUDE_CODE_ACCESS_TOKEN".into(), "synthetic-env".into()),
            ]),
        };
        assert_eq!(
            resolve_credential_origin(&env, &ProviderId::ClaudeCode).unwrap(),
            Some(CredentialOrigin::Env)
        );
        env.vars.remove("CLAUDE_CODE_ACCESS_TOKEN");
        for provider in [ProviderId::ClaudeCode, ProviderId::OpenAiCodex] {
            assert_eq!(
                resolve_credential_origin(&env, &provider).unwrap(),
                Some(CredentialOrigin::OceanAuthFile)
            );
        }
        // A stored refresh token does not make an expired access token the
        // effective source before the runtime's separate refresh pass.
        fs::write(&auth, r#"{"claude-code":{"type":"oauth","access":"expired","refresh":"synthetic","expires":1},"openai-codex":{"type":"oauth","access":"expired","expires":1}}"#).unwrap();
        assert_eq!(
            resolve_credential_origin(&env, &ProviderId::ClaudeCode).unwrap(),
            Some(CredentialOrigin::ClaudeCodeCliAuthFile)
        );
        assert_eq!(
            resolve_credential_origin(&env, &ProviderId::OpenAiCodex).unwrap(),
            Some(CredentialOrigin::CodexCliAuthFile)
        );
        fs::write(&auth, b"invalid json").unwrap();
        assert!(resolve_credential_origin(&env, &ProviderId::ClaudeCode).is_err());
        env.vars
            .insert("CLAUDE_CODE_ACCESS_TOKEN".into(), "synthetic-env".into());
        assert_eq!(
            resolve_credential_origin(&env, &ProviderId::ClaudeCode).unwrap(),
            Some(CredentialOrigin::Env)
        );
    }
    #[test]
    fn native_cli_models_route_without_ocean_credentials() {
        for (spec, provider, model) in [
            ("grok", ProviderId::Grok, "grok-4.7"),
            (
                "grok/grok-4.7-build-fast",
                ProviderId::Grok,
                "grok-4.7-build-fast",
            ),
            ("grok/grok-4.6", ProviderId::Grok, "grok-4.6"),
            ("grok/grok-4.5", ProviderId::Grok, "grok-4.5"),
            ("cursor", ProviderId::Cursor, "auto"),
            ("cursor/auto", ProviderId::Cursor, "auto"),
            ("auto", ProviderId::Cursor, "auto"),
            ("antigravity", ProviderId::Antigravity, "auto"),
            ("antigravity-auto", ProviderId::Antigravity, "auto"),
            ("antigravity/auto", ProviderId::Antigravity, "auto"),
            (
                "antigravity/gemini-4-hydrogen-medium",
                ProviderId::Antigravity,
                "gemini-4-hydrogen-medium",
            ),
            ("antigravity/Model_ID", ProviderId::Antigravity, "Model_ID"),
        ] {
            let config = resolve_provider_config(&env(&[("OCEAN_MODEL", spec)])).unwrap();
            assert_eq!(config.selection.provider, provider, "{spec}");
            assert_eq!(config.selection.model, model, "{spec}");
            assert_eq!(
                config.selection.base_url,
                format!("native-cli://{}", provider.as_str())
            );
            assert!(config.credential.is_none(), "CLI owns auth for {spec}");
            if provider == ProviderId::Antigravity {
                assert_eq!(config.selection.context_window, 1_000_000);
                assert_eq!(config.selection.max_output_tokens, 65_536);
                assert!(!provider.requires_credential());
                assert!(provider.credential_env_names().is_empty());
            }
        }
    }

    #[test]
    fn native_cli_catalog_is_qualified_and_model_accurate() {
        let routes = model_routes();
        for id in [
            "grok/grok-4.7",
            "grok/grok-4.7-build-fast",
            "grok/grok-4.6",
            "grok/grok-4.5",
            "cursor/auto",
            "antigravity/auto",
        ] {
            assert!(routes.iter().any(|route| route.id == id), "missing {id}");
        }
        assert_eq!(catalog_model("grok").unwrap().id, "grok-4.7");
        assert_eq!(catalog_model("cursor").unwrap().id, "auto");
        assert_eq!(catalog_model("auto").unwrap().provider, "cursor");
        for spec in ["antigravity", "antigravity-auto", "antigravity/auto"] {
            let model = catalog_model(spec).unwrap();
            assert_eq!(model.provider, "antigravity");
            assert_eq!(model.id, "auto");
            assert_eq!(model.label, "Antigravity");
        }
        let models = known_models();
        assert!(models.iter().any(|m| m.provider == "grok"));
        assert!(models.iter().any(|m| m.provider == "cursor"));
    }

    #[test]
    fn is_local_model_name_accepts_opaque_ids_and_rejects_blank_ones() {
        for name in [
            "qwen3.8:27b-nvfp4",
            "hf.co/Org/Model_GGUF:Q4_K_M",
            "Mixed-Case",
            "a@peer",
        ] {
            assert!(is_local_model_name(name), "{name}");
        }
        for name in [
            "",
            " ",
            "has space",
            " lead",
            "trail ",
            "tab\tname",
            "nl\nname",
            "nul\0",
        ] {
            assert!(!is_local_model_name(name), "{name:?}");
        }
    }

    #[test]
    fn mesh_peers_reads_only_the_mesh_env_var() {
        assert!(mesh_peers(&ProviderEnv::default()).is_empty());
        assert!(mesh_peers(&env(&[(MESH_PEERS_ENV, "")])).is_empty());
        assert!(mesh_peers(&env(&[("OCEAN_OLLAMA_BASE_URL", STUDIO_PEER)])).is_empty());

        let peers = mesh_peers(&env(&[(
            MESH_PEERS_ENV,
            " studio = http://100.64.0.7:11434/v1/ ,bad name=http://x/v1, nourl,studio=http://dup/v1,box=https://box.example/v1",
        )]));
        assert_eq!(
            peers,
            vec![
                MeshPeer {
                    name: "studio".into(),
                    base_url: STUDIO_PEER.into(),
                },
                MeshPeer {
                    name: "box".into(),
                    base_url: "https://box.example/v1".into(),
                },
            ]
        );
    }

    #[test]
    fn resolves_to_requires_provider_model_and_base_url_to_match() {
        let env = mesh_env(&[]);
        let spec = "mesh/qwen@studio";
        let selection = resolve_model_selection(&{
            let mut probe = env.clone();
            probe.vars.insert("OCEAN_MODEL".into(), spec.into());
            probe
        })
        .unwrap();
        assert_eq!(selection.provider, ProviderId::Mesh);

        let (model, base) = (selection.model.as_str(), selection.base_url.as_str());
        assert!(resolves_to(&env, spec, "mesh", base, model));
        // Trailing slashes on the expected base URL do not matter.
        assert!(resolves_to(&env, spec, "mesh", &format!("{base}/"), model));
        assert!(!resolves_to(&env, spec, "ollama", base, model));
        assert!(!resolves_to(&env, spec, "mesh", base, "other-model"));
        assert!(!resolves_to(
            &env,
            spec,
            "mesh",
            "http://other-host/v1",
            model
        ));
        // An unresolvable spec never matches.
        assert!(!resolves_to(
            &env,
            "mesh/qwen@unknown-peer",
            "mesh",
            base,
            model
        ));
        assert!(!resolves_to(&env, "", "mesh", base, model));
    }

    #[test]
    fn resolves_to_does_not_mutate_the_caller_env() {
        let env = mesh_env(&[("OCEAN_MODEL", "keep-me")]);
        let before = env.clone();
        let _ = resolves_to(&env, "mesh/qwen@studio", "mesh", STUDIO_PEER, "qwen@studio");
        assert_eq!(env, before);
    }

    #[test]
    fn openai_env_key_belongs_to_compatible_endpoint_needs_env_key_and_foreign_host() {
        let env_key = Some(CredentialSource::Env {
            name: "OPENAI_API_KEY".into(),
        });
        let foreign = env(&[("OCEAN_OPENAI_BASE_URL", "http://127.0.0.1:11434/v1")]);
        assert!(openai_env_key_belongs_to_compatible_endpoint(
            &foreign,
            env_key.as_ref()
        ));

        // The base URL naming api.openai.com itself, with any path or slash.
        for url in ["https://api.openai.com/v1", "https://api.openai.com/other/"] {
            let same_host = env(&[("OCEAN_OPENAI_BASE_URL", url)]);
            assert!(
                !openai_env_key_belongs_to_compatible_endpoint(&same_host, env_key.as_ref()),
                "{url}"
            );
        }
        // Unset, blank and whitespace-only base URLs name no other endpoint.
        for base in [None, Some(""), Some("   ")] {
            let vars: Vec<(&str, &str)> = base
                .map(|url| ("OCEAN_OPENAI_BASE_URL", url))
                .into_iter()
                .collect();
            assert!(
                !openai_env_key_belongs_to_compatible_endpoint(&env(&vars), env_key.as_ref()),
                "{base:?}"
            );
        }
        // Surrounding whitespace is trimmed before the host comparison.
        let padded = env(&[("OCEAN_OPENAI_BASE_URL", "  http://localhost:8080/v1  ")]);
        assert!(openai_env_key_belongs_to_compatible_endpoint(
            &padded,
            env_key.as_ref()
        ));

        // Only an env-sourced key is the endpoint's key.
        for source in [
            None,
            Some(CredentialSource::OceanAuthFile {
                path: "/tmp/auth.json".into(),
            }),
            Some(CredentialSource::LoginHub),
            Some(CredentialSource::NotRequired),
        ] {
            assert!(
                !openai_env_key_belongs_to_compatible_endpoint(&foreign, source.as_ref()),
                "{source:?}"
            );
        }
    }

    #[test]
    fn account_block_names_oauth_blocks_and_falls_back_to_the_provider_id() {
        assert_eq!(account_block(&ProviderId::OpenAiCodex), "openai-codex");
        assert_eq!(account_block(&ProviderId::ClaudeCode), "claude-code");
        assert_eq!(account_block(&ProviderId::OpenAiChatGpt), "openai-chatgpt");
        for provider in [
            ProviderId::DeepSeek,
            ProviderId::OpenAi,
            ProviderId::Anthropic,
            ProviderId::KimiCoding,
            ProviderId::OpenAiCompatible,
            ProviderId::Mesh,
            ProviderId::Fake,
        ] {
            assert_eq!(account_block(&provider), provider.as_str());
        }
    }

    #[test]
    fn provider_uses_oauth_blocks_only_for_the_three_oauth_providers() {
        for provider in [
            ProviderId::OpenAiCodex,
            ProviderId::ClaudeCode,
            ProviderId::OpenAiChatGpt,
        ] {
            assert!(provider_uses_oauth_blocks(&provider), "{provider:?}");
        }
        for provider in [
            ProviderId::DeepSeek,
            ProviderId::OpenAi,
            ProviderId::Anthropic,
            ProviderId::MiniMax,
            ProviderId::Kimi,
            ProviderId::KimiCoding,
            ProviderId::Glm,
            ProviderId::Google,
            ProviderId::Xai,
            ProviderId::Grok,
            ProviderId::Cursor,
            ProviderId::Antigravity,
            ProviderId::OpenAiCompatible,
            ProviderId::Ollama,
            ProviderId::LlamaCpp,
            ProviderId::Mesh,
            ProviderId::Fake,
        ] {
            assert!(!provider_uses_oauth_blocks(&provider), "{provider:?}");
        }
    }

    #[test]
    fn resolve_codex_account_id_follows_the_credential_source() {
        let dir = tempfile::tempdir().unwrap();
        let ocean_auth = dir.path().join("auth.json");
        let cli_auth = dir.path().join("codex-auth.json");
        let write_ocean = |body: &str| fs::write(&ocean_auth, body).unwrap();
        let env_with = |auth: bool, cli: bool| ProviderEnv {
            auth_file: auth.then(|| ocean_auth.clone()),
            codex_auth_file: cli.then(|| cli_auth.clone()),
            ..ProviderEnv::default()
        };

        // No configured source, or configured paths that do not exist.
        assert_eq!(resolve_codex_account_id(&env_with(false, false)), None);
        assert_eq!(resolve_codex_account_id(&env_with(true, true)), None);

        // Codex CLI auth JSON supplies the id, trimmed.
        fs::write(
            &cli_auth,
            r#"{"tokens":{"access_token":" cli-token ","account_id":"  acct-cli  "}}"#,
        )
        .unwrap();
        assert_eq!(
            resolve_codex_account_id(&env_with(false, true)).as_deref(),
            Some("acct-cli")
        );

        // A blank id, or a missing one, is None.
        fs::write(
            &cli_auth,
            r#"{"tokens":{"access_token":"cli-token","account_id":"   "}}"#,
        )
        .unwrap();
        assert_eq!(resolve_codex_account_id(&env_with(false, true)), None);
        fs::write(&cli_auth, r#"{"tokens":{"access_token":"cli-token"}}"#).unwrap();
        assert_eq!(resolve_codex_account_id(&env_with(false, true)), None);

        // A CLI file with no access token is not a source.
        fs::write(&cli_auth, r#"{"tokens":{"account_id":"acct-cli"}}"#).unwrap();
        assert_eq!(resolve_codex_account_id(&env_with(false, true)), None);

        // A malformed CLI file is skipped rather than failing.
        fs::write(&cli_auth, "not json").unwrap();
        assert_eq!(resolve_codex_account_id(&env_with(false, true)), None);

        // A valid Ocean OAuth block wins over the CLI file, with its own id.
        fs::write(
            &cli_auth,
            r#"{"tokens":{"access_token":"cli-token","account_id":"acct-cli"}}"#,
        )
        .unwrap();
        write_ocean(
            r#"{"openai-codex":{"type":"oauth","access":"ocean-token","accountId":" acct-ocean "}}"#,
        );
        assert_eq!(
            resolve_codex_account_id(&env_with(true, true)).as_deref(),
            Some("acct-ocean")
        );

        // The id never mixes sources: an Ocean block without an id does not
        // borrow the CLI file's id.
        write_ocean(r#"{"openai-codex":{"type":"oauth","access":"ocean-token"}}"#);
        assert_eq!(resolve_codex_account_id(&env_with(true, true)), None);

        // An expired Ocean block falls back to the CLI file's id.
        write_ocean(
            r#"{"openai-codex":{"type":"oauth","access":"ocean-token","expires":1,"accountId":"acct-ocean"}}"#,
        );
        assert_eq!(
            resolve_codex_account_id(&env_with(true, true)).as_deref(),
            Some("acct-cli")
        );

        // A malformed Ocean auth file is an error, which reads as no id.
        write_ocean("not json");
        assert_eq!(resolve_codex_account_id(&env_with(true, true)), None);
    }
}

#[cfg(test)]
mod profile_path_tests {
    use super::*;
    use std::ffi::OsStr;

    /// The public injected-value entry point is the same resolver as
    /// `default_config_dir`, so a client that mirrors the daemon's store
    /// (TUI session discovery) cannot drift from the daemon's precedence.
    #[test]
    fn config_dir_from_matches_the_daemon_selection_order() {
        let ocean = OsStr::new("explicit-ocean");
        let xdg = OsStr::new("explicit-xdg");
        // Native absolute HOME: on Windows `home_dir_with` accepts only a
        // `Path::is_absolute()` HOME (drive prefix + root), so a rooted
        // `/users/fixture` literal would be rejected and, with no profile
        // supplied, the last selection would be `None`. `temp_dir()` is
        // absolute on every platform. No I/O: the directory is never created.
        let home = std::env::temp_dir().join("ocean-providers-config-home");
        let home: &OsStr = home.as_os_str();
        assert_eq!(
            config_dir_from(Some(ocean), Some(xdg), Some(home), None),
            Some(PathBuf::from(ocean)),
            "OCEAN_CONFIG_DIR wins"
        );
        assert_eq!(
            config_dir_from(None, Some(xdg), Some(home), None),
            Some(PathBuf::from(xdg).join("ocean-rs")),
            "XDG_CONFIG_HOME is next"
        );
        assert_eq!(
            config_dir_from(None, None, Some(home), None),
            Some(PathBuf::from(home).join(".config/ocean-rs")),
            "HOME keeps the historical default"
        );
        assert_eq!(config_dir_from(None, None, None, None), None);
    }

    /// Windows selects only an absolute implicit home, so the HOME fixture
    /// in `config_dir_from_matches_the_daemon_selection_order` must be native
    /// absolute for the shared precedence test to hold here. A rooted
    /// `/users/fixture` is refused and yields to the absolute profile.
    #[cfg(windows)]
    #[test]
    fn windows_config_dir_from_refuses_a_rooted_home_for_the_profile() {
        let profile = std::env::temp_dir()
            .join("ocean-providers-config-profile")
            .into_os_string();
        assert_eq!(
            config_dir_from(
                None,
                None,
                Some(OsStr::new("/users/fixture")),
                Some(&profile)
            ),
            Some(PathBuf::from(&profile).join(".config/ocean-rs")),
            "a rooted-but-not-absolute HOME yields to USERPROFILE"
        );
        assert_eq!(
            config_dir_from(None, None, Some(OsStr::new("/users/fixture")), None),
            None,
            "without a profile there is no implicit home"
        );
    }

    #[test]
    fn profile_config_overrides_keep_their_existing_precedence() {
        let ocean = OsStr::new("explicit-ocean");
        let xdg = OsStr::new("explicit-xdg");
        assert_eq!(
            config_dir_with(Some(ocean), Some(xdg), None, None),
            Some(PathBuf::from(ocean))
        );
        assert_eq!(
            config_dir_with(None, Some(xdg), None, None),
            Some(PathBuf::from(xdg).join("ocean-rs"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_profile_supplies_default_state_and_credentials_without_home() {
        let profile = OsStr::new(r"C:\Users\Coworker");
        let selected = home_dir_with(None, Some(profile)).unwrap();
        assert_eq!(selected, PathBuf::from(profile));
        assert_eq!(
            config_dir_with(None, None, None, Some(profile)),
            Some(selected.join(".config/ocean-rs"))
        );
        let explicit_home = OsStr::new(r"D:\Ocean Home");
        assert_eq!(
            home_dir_with(Some(explicit_home), Some(profile)),
            Some(PathBuf::from(explicit_home))
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_profile_refuses_relative_and_empty_implicit_homes() {
        let profile = OsStr::new(r"C:\Users\Coworker");
        for bad in ["", "relative", r"C:relative", r"\drive-relative"] {
            assert_eq!(
                home_dir_with(Some(OsStr::new(bad)), Some(profile)),
                Some(PathBuf::from(profile))
            );
            assert_eq!(home_dir_with(None, Some(OsStr::new(bad))), None);
        }
        assert_eq!(config_dir_with(None, None, None, None), None);
    }

    #[cfg(not(windows))]
    #[test]
    fn profile_unix_home_and_missing_home_behavior_are_unchanged() {
        let home = OsStr::new("/users/fixture");
        assert_eq!(
            home_dir_with(Some(home), Some(OsStr::new("ignored"))),
            Some(PathBuf::from(home))
        );
        assert_eq!(home_dir_with(None, Some(OsStr::new("ignored"))), None);
        assert_eq!(
            config_dir_with(None, None, Some(home), None),
            Some(PathBuf::from(home).join(".config/ocean-rs"))
        );
        assert_eq!(config_dir_with(None, None, None, None), None);
    }
}

#[cfg(test)]
mod native_readiness_tests {
    use super::*;
    #[test]
    fn native_cli_not_signed_in_is_explicit() {
        for spec in ["grok/grok-4.6", "cursor/auto", "antigravity/auto"] {
            let mut env = ProviderEnv::default();
            env.vars.insert("OCEAN_MODEL".into(), spec.into());
            let cfg = resolve_provider_config(&env).unwrap();
            let status = provider_readiness(&cfg, NativeCliStatus::Unauthenticated);
            assert!(!status.ok);
            assert!(status.error.unwrap().to_string().contains("not signed in"));
            assert_eq!(status.unready, UnreadyReason::Unauthenticated.into());
            let unavailable = provider_readiness(&cfg, NativeCliStatus::Unavailable);
            assert_eq!(unavailable.unready, UnreadyReason::CliUnavailable.into());
            let spent = provider_readiness(&cfg, NativeCliStatus::OutOfCredit);
            assert!(!spent.ok);
            assert!(spent
                .error
                .unwrap()
                .to_string()
                .contains("balance is exhausted"));
            assert_eq!(spent.unready, UnreadyReason::QuotaExhausted.into());
        }
    }
}

#[cfg(test)]
mod backup_account_tests {
    use super::*;
    use std::cmp::Ordering;

    fn env_for(dir: &Path, root: serde_json::Value) -> ProviderEnv {
        let auth = dir.join("auth.json");
        std::fs::write(&auth, serde_json::to_vec(&root).unwrap()).unwrap();
        ProviderEnv {
            vars: BTreeMap::new(),
            auth_file: Some(auth),
            codex_auth_file: None,
        }
    }

    #[test]
    fn codex_backups_follow_the_primary_in_label_order() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(
            dir.path(),
            serde_json::json!({
                "openai-codex": {"type":"oauth","access":"main-token","accountId":"acct-main"},
                "openai-codex#10": {"type":"oauth","access":"ten-token"},
                "openai-codex#2": {"type":"oauth","access":"two-token","accountId":"acct-two"},
                "openai-codex#spare": {"type":"oauth","access":"spare-token"},
                "openai-codex#expired": {"type":"oauth","access":"old","expires":1},
                "openai-codex#same": {"type":"oauth","access":"main-token"},
            }),
        );
        let accounts = provider_accounts(&env, &ProviderId::OpenAiCodex);
        let labels: Vec<_> = accounts.iter().map(|a| a.label.as_str()).collect();
        assert_eq!(labels, ["main", "2", "10", "spare"]);
        assert_eq!(accounts[0].account_id.as_deref(), Some("acct-main"));
        assert_eq!(accounts[1].account_id.as_deref(), Some("acct-two"));
        assert_eq!(accounts[1].credential.secret.expose(), "two-token");
        assert_eq!(accounts[1].credential.kind, CredentialKind::OAuthBearer);
    }

    #[test]
    fn api_key_providers_take_backup_keys_and_unrelated_blocks_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(
            dir.path(),
            serde_json::json!({
                "glm": {"api_key":"glm-main"},
                "glm#2": {"api_key":"glm-two"},
                "glm-other#2": {"api_key":"nope"},
            }),
        );
        let accounts = provider_accounts(&env, &ProviderId::Glm);
        let labels: Vec<_> = accounts.iter().map(|a| a.label.as_str()).collect();
        assert_eq!(labels, ["main", "2"]);
        assert_eq!(accounts[1].credential.kind, CredentialKind::ApiKey);
    }

    #[test]
    fn extra_codex_cli_homes_are_backups() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join(".codex-work");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("auth.json"),
            r#"{"tokens":{"access_token":"cli-token","account_id":"acct-cli"}}"#,
        )
        .unwrap();
        let mut env = env_for(
            dir.path(),
            serde_json::json!({"openai-codex": {"type":"oauth","access":"main-token"}}),
        );
        env.vars.insert(
            ENV_CODEX_BACKUP_AUTH_FILES.into(),
            home.join("auth.json").display().to_string(),
        );
        let accounts = provider_accounts(&env, &ProviderId::OpenAiCodex);
        assert_eq!(accounts.len(), 2);
        assert_eq!(accounts[1].label, "codex-work");
        assert_eq!(accounts[1].account_id.as_deref(), Some("acct-cli"));
    }

    #[test]
    fn repeated_labels_are_made_unique() {
        let dir = tempfile::tempdir().unwrap();
        let mut files = Vec::new();
        for (owner, token) in [("a", "tok-a"), ("b", "tok-b")] {
            let home = dir.path().join(owner).join(".codex");
            std::fs::create_dir_all(&home).unwrap();
            let file = home.join("auth.json");
            std::fs::write(
                &file,
                format!(r#"{{"tokens":{{"access_token":"{token}"}}}}"#),
            )
            .unwrap();
            files.push(file);
        }
        let mut env = env_for(
            dir.path(),
            serde_json::json!({
                "openai-codex": {"type":"oauth","access":"main-token"},
                "openai-codex#codex": {"type":"oauth","access":"file-token"},
            }),
        );
        env.vars.insert(
            ENV_CODEX_BACKUP_AUTH_FILES.into(),
            std::env::join_paths(&files)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
        let labels: Vec<_> = provider_accounts(&env, &ProviderId::OpenAiCodex)
            .into_iter()
            .map(|a| a.label)
            .collect();
        assert_eq!(labels, ["main", "codex", "codex-2", "codex-3"]);
    }

    #[test]
    fn a_single_login_is_a_pool_of_one() {
        let dir = tempfile::tempdir().unwrap();
        let env = env_for(
            dir.path(),
            serde_json::json!({"openai-codex": {"type":"oauth","access":"main-token"}}),
        );
        assert_eq!(provider_accounts(&env, &ProviderId::OpenAiCodex).len(), 1);
    }

    #[test]
    fn account_label_order_compares_numeric_labels_by_value() {
        assert_eq!(account_label_order("2", "10"), Ordering::Less);
        assert_eq!(account_label_order("10", "2"), Ordering::Greater);
        assert_eq!(account_label_order("7", "7"), Ordering::Equal);
    }

    #[test]
    fn account_label_order_puts_numeric_labels_before_names() {
        assert_eq!(account_label_order("9", "alpha"), Ordering::Less);
        assert_eq!(account_label_order("alpha", "3"), Ordering::Greater);
    }

    #[test]
    fn account_label_order_falls_back_to_lexical_for_names() {
        assert_eq!(account_label_order("alpha", "beta"), Ordering::Less);
        assert_eq!(account_label_order("work", "work"), Ordering::Equal);
    }

    #[test]
    fn account_label_order_sorts_mixed_labels() {
        let mut labels = ["work", "10", "2", "home", "1"];
        labels.sort_by(|a, b| account_label_order(a, b));
        assert_eq!(labels, ["1", "2", "10", "home", "work"]);
    }

    #[test]
    fn auth_file_key_follows_lookup_order() {
        // /providers/{p}/api_key wins over /{p}/api_key and /{p}/key.
        let json = serde_json::json!({
            "providers": { "x": { "api_key": "nested" } },
            "x": { "api_key": "top-api", "key": "top-key" },
        });
        assert_eq!(auth_file_key(&json, "x"), Some("nested"));

        // /{p}/api_key wins over /{p}/key.
        let json = serde_json::json!({ "x": { "api_key": "top-api", "key": "top-key" } });
        assert_eq!(auth_file_key(&json, "x"), Some("top-api"));

        // /{p}/key alone is returned.
        let json = serde_json::json!({ "x": { "key": "top-key" } });
        assert_eq!(auth_file_key(&json, "x"), Some("top-key"));

        // Missing provider returns None.
        let json = serde_json::json!({ "other": { "api_key": "k" } });
        assert_eq!(auth_file_key(&json, "x"), None);
    }

    #[test]
    fn auth_file_key_trims_and_rejects_blank_or_non_string() {
        let json = serde_json::json!({ "x": { "api_key": " tok " } });
        assert_eq!(auth_file_key(&json, "x"), Some("tok"));

        let json = serde_json::json!({ "x": { "api_key": "   " } });
        assert_eq!(auth_file_key(&json, "x"), None);

        let json = serde_json::json!({ "x": { "api_key": 42 } });
        assert_eq!(auth_file_key(&json, "x"), None);
    }
}
