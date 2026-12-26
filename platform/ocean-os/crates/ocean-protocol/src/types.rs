use ocean_providers::{
    mesh_wire_model, model_facts, openai_uses_responses, CredentialKind, ListedModel, ModelFacts,
    ModelSelection, ProviderId, ResolvedCredential,
};
pub use ocean_providers::{PromptCache, ThinkingLevel, ThinkingLevels};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{NativeConversationSlot, NativeRun, NativeRunLog};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Content {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "thinking")]
    Thinking {
        thinking: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        thinking_signature: Option<String>,
    },
    #[serde(rename = "image")]
    Image { data: String, mime_type: String },
    #[serde(rename = "toolCall")]
    ToolCall {
        id: String,
        name: String,
        #[serde(default)]
        arguments: Value,
        /// Opaque Gemini metadata attached to this tool call on replay.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thought_signature: Option<String>,
    },
}

impl Content {
    pub fn text(s: impl Into<String>) -> Self {
        Content::Text { text: s.into() }
    }
    pub fn as_text(&self) -> Option<&str> {
        if let Content::Text { text } = self {
            Some(text)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
    /// OCEAN-164: reasoning/thinking tokens billed by the provider on reasoning
    /// models. This is a SUBSET of `output` (and therefore of `total_tokens`),
    /// not an additional bucket — every provider already counts reasoning inside
    /// its output/total figures:
    ///   - OpenAI Chat Completions: `completion_tokens_details.reasoning_tokens`
    ///     ⊆ `completion_tokens`
    ///   - OpenAI/Codex Responses: `output_tokens_details.reasoning_tokens`
    ///     ⊆ `output_tokens`
    ///   - Gemini: `thoughtsTokenCount` ⊆ `totalTokenCount`
    ///   - Anthropic: thinking is billed inside `output_tokens`; there is no
    ///     separate usage field, so this stays 0 on Anthropic.
    ///
    /// It is surfaced so the HUD can show how much of `output` was reasoning;
    /// it must NOT be added into `total_tokens` (that would double-count).
    #[serde(default)]
    pub reasoning: u64,
    #[serde(default)]
    pub total_tokens: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StopReason {
    Stop,
    Length,
    ToolUse,
    Error,
    Aborted,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "camelCase")]
pub enum Message {
    #[serde(rename = "user")]
    User {
        content: Vec<Content>,
        #[serde(default = "now_ms")]
        timestamp: i64,
    },
    #[serde(rename = "assistant")]
    Assistant(AssistantMessage),
    #[serde(rename = "toolResult")]
    ToolResult(ToolResultMessage),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssistantMessage {
    pub content: Vec<Content>,
    pub api: String,
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub usage: Usage,
    pub stop_reason: StopReason,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error_message: Option<String>,
    /// What the native CLI did that wrote this answer. No provider gets it: see
    /// [`crate::native_run`].
    #[serde(
        skip_serializing_if = "Option::is_none",
        default,
        deserialize_with = "crate::native_run::if_readable"
    )]
    pub native_run: Option<Box<NativeRun>>,
    #[serde(default = "now_ms")]
    pub timestamp: i64,
}

impl AssistantMessage {
    /// How full the context was after this message, or zero when nothing
    /// measured it. A native CLI reports the sum of its own rounds, which can
    /// be many times its window.
    pub fn context_tokens(&self) -> u64 {
        if self.api == "native-cli" {
            0
        } else {
            self.usage.total_tokens
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResultMessage {
    pub tool_call_id: String,
    pub tool_name: String,
    pub content: Vec<Content>,
    pub is_error: bool,
    #[serde(default = "now_ms")]
    pub timestamp: i64,
}

/// What every [`Message::runtime_note`] starts with.
pub const RUNTIME_NOTE_PREFIX: &str = "[Ocean runtime: ";

impl Message {
    pub fn user_text(s: impl Into<String>) -> Self {
        Message::User {
            content: vec![Content::text(s)],
            timestamp: now_ms(),
        }
    }

    /// Advice from the runtime to the model in the middle of a turn. It is a
    /// row of its own after a round's tool results, so nothing the provider has
    /// already cached changes. The model reads it as a user message; a reader
    /// of the saved session must not take it for something a person said (see
    /// [`Message::is_runtime_note`]).
    pub fn runtime_note(text: &str) -> Self {
        Self::user_text(format!("{RUNTIME_NOTE_PREFIX}{text}]"))
    }

    pub fn is_runtime_note(&self) -> bool {
        let Message::User { content, .. } = self else {
            return false;
        };
        matches!(content.as_slice(), [Content::Text { text }]
            if text.starts_with(RUNTIME_NOTE_PREFIX) && text.ends_with(']'))
    }
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Tool schema definition matching the unified ocean-protocol Tool interface.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    pub description: String,
    /// JSON Schema for the tool parameters (object schema).
    pub parameters: Value,
}

/// One request-only dynamic tool declaration and its transcript position.
///
/// Groups remain separate because Kimi visibility begins at the declaration's
/// position. Merging later discoveries into an earlier declaration would mutate
/// the cached prefix and falsely make tools visible before they were loaded.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DynamicToolDeclaration {
    pub tools: Vec<Tool>,
    /// Transcript-message index before which this content-less system message
    /// is inserted. The index excludes the ordinary leading system prompt.
    pub before_message: usize,
}

/// Provider request policy for model-authored tool calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolChoice {
    /// Preserve provider default selection behavior.
    #[default]
    Auto,
    /// Forbid model-authored tool calls for this request.
    None,
}

impl ToolChoice {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Context {
    pub system_prompt: Option<String>,
    pub messages: Vec<Message>,
    /// Tools declared globally at the request top level.
    pub tools: Vec<Tool>,
    /// Ordered full tool-declaration epochs injected for this request. This is
    /// never persisted directly; the runtime reconstructs it from transcript
    /// search results and surviving historical calls.
    pub dynamic_tool_declarations: Vec<DynamicToolDeclaration>,
    pub tool_choice: ToolChoice,
}

/// How a provider should present its credential on the request wire.
///
/// Carries no secret material — the token still arrives via
/// [`StreamOptions::api_key`]. The enum only selects the header convention.
///
/// Defaults to [`AuthMethod::ApiKey`], the Anthropic Messages convention of an
/// `x-api-key: <secret>` header, so existing callers using default options keep
/// their historical wire shape. [`AuthMethod::Bearer`] is for OAuth-style
/// providers (e.g. Claude Code plan OAuth, OpenAI Codex OAuth) whose credential
/// is an access token sent as `authorization: Bearer <secret>` instead of an
/// API key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthMethod {
    /// API-key auth: `x-api-key: <secret>`. Anthropic default; preserved for
    /// backward compatibility.
    #[default]
    ApiKey,
    /// OAuth bearer auth: `authorization: Bearer <secret>`.
    Bearer,
}

impl AuthMethod {
    /// How `credential` is presented; without one, the way an API key is.
    pub fn of(credential: Option<&ResolvedCredential>) -> Self {
        match credential.map(|credential| &credential.kind) {
            Some(CredentialKind::OAuthBearer) => Self::Bearer,
            Some(CredentialKind::ApiKey) | None => Self::ApiKey,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct StreamOptions {
    /// Native CLI execution is disabled unless the agent checked an explicit
    /// daemon-owned skip-all policy. Not inferred from tool schemas or API keys.
    pub native_cli_authorized: bool,
    pub native_cli_cwd: Option<std::path::PathBuf>,
    /// How many steps ([`NativeRun::steps_taken`]) a native run may take before it is
    /// stopped. `None`: as many as it needs.
    pub native_cli_steps: Option<u32>,
    /// Gets the record of a native run while the program works.
    pub native_run: Option<NativeRunLog>,
    /// Lets a native CLI go on with the conversation in it, and gets the one that its
    /// run leaves. `None`: every run starts with the whole chat.
    pub native_conversation: Option<NativeConversationSlot>,
    /// The request belongs to a chat, an agent or a room that stays on its owner's own
    /// computers. [`crate::stream_simple`] refuses one that would leave them.
    pub local_only: bool,
    /// The answer has to be JSON of this shape, as far as the provider can enforce it.
    pub answer_shape: Option<crate::AnswerShape>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    pub api_key: Option<String>,
    /// Canonical Ocean credential authority for real-turn readiness observations.
    pub readiness_provider: Option<String>,
    /// Optional persistence seam; standalone protocol users remain side-effect free.
    pub readiness_observer: Option<crate::ReadinessObserver>,
    /// Who asks and where the row of this request goes. Without one nothing is
    /// measured.
    pub meter: Option<crate::Meter>,
    pub reasoning: Option<ThinkingLevel>,
    /// Stable identity for one agent session. Providers may use this for prompt
    /// cache routing and request correlation across multiple model rounds.
    pub session_id: Option<String>,

    /// Cancellation token honored by the provider HTTP client and SSE loop.
    pub cancel: Option<tokio_util::sync::CancellationToken>,
    /// Override base URL (used by OpenAI-compatible passthrough providers).
    pub base_url: Option<String>,
    /// Upstream wire API for a hub-routed model. The override URL belongs to
    /// this upstream API, while the model URL identifies the hub.
    pub hub_upstream_api: Option<String>,
    /// Optional custom request headers.
    pub headers: std::collections::BTreeMap<String, String>,
    /// How to present `api_key` on the wire. Defaults to [`AuthMethod::ApiKey`],
    /// preserving the historical Anthropic `x-api-key` behavior for callers
    /// using default options.
    pub auth: AuthMethod,
    /// Optional sink notified each time this request is retried, so a caller
    /// with a user-facing event stream can say "reconnecting, attempt 2/8"
    /// instead of leaving a client on a silent spinner. `None` (the default)
    /// keeps retries log-only, exactly as before.
    pub retry_observer: Option<crate::retry::RetryObserver>,
    /// Request-specific retry policy. Daemon callers use this for provider/model
    /// overrides; standalone callers retain the process-wide environment policy.
    pub retry_config: Option<crate::retry::RetryConfig>,
    /// Go at once also at a login that was just rate limited, because the caller has
    /// another way if it refuses.
    pub skips_line: bool,
}

impl StreamOptions {
    /// Resolve this request's retry policy, falling back to the cached process
    /// policy when the caller did not supply an override.
    pub fn effective_retry_config(&self) -> &crate::retry::RetryConfig {
        match self.retry_config.as_ref() {
            Some(config) => config,
            None => crate::retry::retry_config(),
        }
    }

    /// Send one request, without the request loop's own repeats.
    pub fn send_once(&mut self) {
        self.retry_config = Some(crate::retry::RetryConfig {
            max_attempts: 1,
            ..self.effective_retry_config().clone()
        });
    }
}

/// Model descriptor — analogous to the Model<TApi> interface in ocean-protocol.
#[derive(Debug, Clone)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub api: String,
    pub provider: String,
    pub base_url: String,
    pub thinking: ThinkingLevels,
    /// Whether the model takes pictures. When false the encoders send a short
    /// note in the place of each one: a model that takes none answers 400, and
    /// would do so for every later request of the same chat (OCEAN-386).
    pub supports_images: bool,
    pub cache: PromptCache,
    pub context_window: u32,
    pub max_tokens: u32,
}

/// Whether this is a model of the K3 series on Kimi's metered API. These always
/// think, want their earlier reasoning back and take tool declarations inside
/// `messages`; K2.x rejects such a declaration during tokenization.
pub fn is_kimi_k3(provider: &str, model: &str) -> bool {
    provider == "kimi"
        && model
            .strip_prefix("kimi-k3")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

impl Model {
    /// Whether this is a Kimi K3 route delegated through the Ocean hub.
    pub fn supports_dynamic_tools_via_hub(&self) -> bool {
        self.api == "ocean-hub" && is_kimi_k3(&self.provider, &self.id)
    }

    /// Whether this exact route supports request-scoped dynamic tool
    /// declarations.
    pub fn supports_dynamic_tools(&self) -> bool {
        self.api == "openai-completions"
            && is_kimi_k3(&self.provider, &self.id)
            && self.base_url.trim_end_matches('/') == "https://api.moonshot.ai/v1"
    }

    /// The prompt size, in tokens, above which the provider charges more for the
    /// whole request.
    pub fn long_prompt_price_step(&self) -> Option<u32> {
        let price = model_facts(&self.provider, &self.id).price?;
        Some(price.long_prompt?.above)
    }

    /// A model on the wire of `api`, with what `ocean-providers` knows about it.
    fn new(
        api: &str,
        provider: impl Into<String>,
        id: impl Into<String>,
        base_url: impl Into<String>,
        context_window: u32,
        max_tokens: u32,
    ) -> Self {
        let (provider, id) = (provider.into(), id.into());
        let facts = model_facts(&provider, &id);
        Self {
            name: id.clone(),
            id,
            api: api.into(),
            provider,
            base_url: base_url.into(),
            thinking: facts.thinking,
            supports_images: facts.images,
            cache: facts.cache,
            context_window,
            max_tokens,
        }
    }

    /// The model that a route selects, on the wire that its provider speaks.
    pub fn from_selection(selection: &ModelSelection) -> Self {
        let provider = selection.provider.as_str();
        let id = selection.model.as_str();
        let base_url = selection.base_url.as_str();
        let (window, reply) = (selection.context_window, selection.max_output_tokens);
        let model = match selection.provider {
            ProviderId::Grok | ProviderId::Cursor | ProviderId::Antigravity => {
                Self::new("native-cli", provider, id, base_url, window, reply)
            }
            ProviderId::OpenAiCodex => Self::codex(id, window, reply),
            // A ChatGPT plan speaks as OpenAI but has models of its own.
            ProviderId::OpenAiChatGpt => Self {
                provider: "openai".into(),
                ..Self::new("openai-responses", provider, id, base_url, window, reply)
            },
            ProviderId::OpenAi if openai_uses_responses(id) => {
                Self::openai_responses(id, base_url, window, reply)
            }
            ProviderId::KimiCoding => Self::kimi_coding(id, base_url, window, reply),
            ProviderId::Anthropic | ProviderId::ClaudeCode => Self::claude(id, window, reply),
            ProviderId::Google => Self::gemini(id, window, reply),
            // The selection keeps `@<peer>` in its model id; the peer is sent the
            // model's own name.
            ProviderId::Mesh => {
                Self::openai_compat(provider, mesh_wire_model(id), base_url, window, reply)
            }
            ProviderId::DeepSeek
            | ProviderId::Fake
            | ProviderId::Glm
            | ProviderId::Kimi
            | ProviderId::LlamaCpp
            | ProviderId::MiniMax
            | ProviderId::Ollama
            | ProviderId::OpenAi
            | ProviderId::OpenAiCompatible
            | ProviderId::Xai => Self::openai_compat(provider, id, base_url, window, reply),
        };
        Self {
            base_url: base_url.into(),
            ..model
        }
    }

    /// Put what the route's own server lists about this model in the place of
    /// what Ocean assumed.
    pub fn apply(&mut self, listed: &ListedModel) {
        let facts = ModelFacts {
            context_window: self.context_window,
            max_output_tokens: self.max_tokens,
            thinking: self.thinking,
            images: self.supports_images,
            cache: self.cache,
            price: None,
        }
        .listed_as(listed);
        self.context_window = facts.context_window;
        self.max_tokens = facts.max_output_tokens;
        self.thinking = facts.thinking;
        self.supports_images = facts.images;
    }

    /// A model of the Kimi Code plan, spoken over the Anthropic Messages wire at
    /// api.kimi.com/coding. It reuses Ocean's Claude request/stream/thinking
    /// handling; auth is x-api-key with the subscription key (TASK-19).
    pub fn kimi_coding(
        id: impl Into<String>,
        base_url: impl Into<String>,
        context_window: u32,
        max_tokens: u32,
    ) -> Self {
        let api = "anthropic-messages";
        Self::new(api, "kimi-coding", id, base_url, context_window, max_tokens)
    }

    /// A Claude model on the Messages API.
    pub fn claude(id: impl Into<String>, context_window: u32, max_tokens: u32) -> Self {
        let base_url = "https://api.anthropic.com";
        let api = "anthropic-messages";
        Self::new(api, "anthropic", id, base_url, context_window, max_tokens)
    }

    pub fn anthropic_claude_sonnet_4_6() -> Self {
        Self::claude("claude-sonnet-4-6", 1_000_000, 128_000)
    }

    pub fn openai_gpt_4o_mini() -> Self {
        let base_url = "https://api.openai.com/v1";
        Self::openai_compat("openai", "gpt-4o-mini", base_url, 128_000, 16_384)
    }

    /// Any Gemini id on the v1beta generativelanguage surface.
    pub fn gemini(id: impl Into<String>, context_window: u32, max_tokens: u32) -> Self {
        let base_url = "https://generativelanguage.googleapis.com";
        let api = "google-generative-ai";
        Self::new(api, "google", id, base_url, context_window, max_tokens)
    }

    /// Official OpenAI Responses API authenticated by an API key.
    pub fn openai_responses(
        id: impl Into<String>,
        base_url: impl Into<String>,
        context_window: u32,
        max_tokens: u32,
    ) -> Self {
        let api = "openai-responses";
        Self::new(api, "openai", id, base_url, context_window, max_tokens)
    }

    /// Codex (Responses API) over a ChatGPT/Codex OAuth subscription token.
    /// Used for the GPT models that run without an API key.
    pub fn codex(id: impl Into<String>, context_window: u32, max_tokens: u32) -> Self {
        let base_url = "https://chatgpt.com/backend-api/codex";
        let api = "codex-responses";
        Self::new(
            api,
            "openai-codex",
            id,
            base_url,
            context_window,
            max_tokens,
        )
    }

    /// OpenAI-compatible passthrough: any provider whose API matches OpenAI Chat
    /// Completions (OpenRouter, Together, Groq, Cerebras, DeepSeek, Fireworks,
    /// xAI, etc.). Construct via `openai_compat("groq", "...", "...", ...)`
    /// or by overriding `base_url`.
    pub fn openai_compat(
        provider: impl Into<String>,
        id: impl Into<String>,
        base_url: impl Into<String>,
        context_window: u32,
        max_tokens: u32,
    ) -> Self {
        let api = "openai-completions";
        Self::new(api, provider, id, base_url, context_window, max_tokens)
    }
}

/// Events emitted by streaming completions, matching `AssistantMessageEvent` in ocean-protocol.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AssistantMessageEvent {
    /// Native stdout activity; usage is the latest cumulative turn snapshot.
    NativeProgress {
        usage: Usage,
    },
    /// A native CLI is about to start. What follows can have effects, so nobody may ask
    /// for this reply again.
    NativeRun,
    /// Observational native activity, never an Ocean tool execution request.
    NativeToolStart {
        id: String,
        name: String,
        arguments: Value,
    },
    NativeToolEnd {
        id: String,
        name: String,
        is_error: bool,
    },
    Start,
    TextStart {
        content_index: usize,
    },
    TextDelta {
        content_index: usize,
        delta: String,
    },
    TextEnd {
        content_index: usize,
        content: String,
    },
    ThinkingStart {
        content_index: usize,
    },
    ThinkingDelta {
        content_index: usize,
        delta: String,
    },
    ThinkingEnd {
        content_index: usize,
        content: String,
    },
    ToolCallStart {
        content_index: usize,
        id: String,
        name: String,
    },
    ToolCallDelta {
        content_index: usize,
        delta: String,
    },
    ToolCallEnd {
        content_index: usize,
        id: String,
        name: String,
        arguments: Value,
    },
    Done {
        reason: StopReason,
        message: AssistantMessage,
    },
    Error {
        reason: StopReason,
        error: AssistantMessage,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::DeserializeOwned;
    use serde::Serialize;
    use serde_json::{json, Value};

    #[test]
    fn long_prompt_price_step_comes_from_the_price_of_the_model() {
        let step = |provider: &str, id: &str| {
            Model::openai_compat(provider, id, "http://localhost", 1_000_000, 8_000)
                .long_prompt_price_step()
        };
        assert_eq!(step("openai", "gpt-6.3-astra"), Some(272_000));
        assert_eq!(step("xai", "grok-4.7"), Some(199_999));
        assert_eq!(step("anthropic", "claude-haiku-5-5"), Some(100_000));
        assert_eq!(step("anthropic", "claude-haiku-4-5"), None);
        assert_eq!(step("ollama", "a-local-model"), None);
    }

    #[test]
    fn effective_retry_config_uses_global_unless_overridden() {
        let global = crate::retry::retry_config();
        let options = StreamOptions::default();
        assert!(std::ptr::eq(options.effective_retry_config(), global));

        let max_attempts = if global.max_attempts == 1 { 2 } else { 1 };
        let options = StreamOptions {
            retry_config: Some(crate::retry::RetryConfig {
                max_attempts,
                ..Default::default()
            }),
            ..options
        };
        assert_eq!(options.effective_retry_config().max_attempts, max_attempts);
    }

    #[test]
    fn supports_dynamic_tools_via_hub_requires_a_kimi_k3_route() {
        for (api, provider, id, expected) in [
            ("ocean-hub", "kimi", "kimi-k3", true),
            ("ocean-hub", "kimi", "kimi-k3.1-pro", true),
            ("ocean-hub", "kimi", "kimi-k3.1-pro-highspeed", true),
            ("ocean-hub", "kimi", "kimi-k30", false),
            ("ocean-hub", "kimi", "kimi-k2.5", false),
            ("ocean-hub", "moonshot", "kimi-k3", false),
            ("openai-completions", "kimi", "kimi-k3", false),
        ] {
            let model = Model {
                api: api.into(),
                ..Model::openai_compat(provider, id, "", 0, 0)
            };
            assert_eq!(
                model.supports_dynamic_tools_via_hub(),
                expected,
                "{api}/{provider}/{id}"
            );
        }
    }

    /// The selection of `spec`, with an address and limits that are only its own.
    fn selection(spec: &str) -> ModelSelection {
        let env = ocean_providers::ProviderEnv {
            vars: [
                ("OCEAN_MODEL", spec),
                ("OCEAN_OPENAI_BASE_URL", "http://127.0.0.1:9/v1"),
                ("OCEAN_MESH_PEERS", "studio=http://127.0.0.1:9/v1"),
            ]
            .map(|(name, value)| (name.into(), value.into()))
            .into(),
            ..Default::default()
        };
        ModelSelection {
            base_url: "http://route.example/v1".into(),
            context_window: 456,
            max_output_tokens: 78,
            ..ocean_providers::resolve_model_selection(&env).unwrap()
        }
    }

    #[test]
    fn a_route_speaks_the_wire_of_its_provider() {
        const CHAT: &str = "openai-completions";
        const RESPONSES: &str = "openai-responses";
        const MESSAGES: &str = "anthropic-messages";
        const NATIVE: &str = "native-cli";
        for (spec, api, provider, id) in [
            (
                "anthropic/claude-opus-5-6",
                MESSAGES,
                "anthropic",
                "claude-opus-5-6",
            ),
            (
                "claude-code/claude-haiku-5-5",
                MESSAGES,
                "anthropic",
                "claude-haiku-5-5",
            ),
            // A model that is newer than this build.
            (
                "anthropic/claude-opus-7",
                MESSAGES,
                "anthropic",
                "claude-opus-7",
            ),
            // Sessions still hold these older names, which the API does not know.
            (
                "claude-code-fable-5",
                MESSAGES,
                "anthropic",
                "claude-fable-5",
            ),
            (
                "claude-code/claude-code-opus-5",
                MESSAGES,
                "anthropic",
                "claude-opus-5",
            ),
            ("kimi-coding/k3.1-pro", MESSAGES, "kimi-coding", "k3.1-pro"),
            (
                "google/gemini-4-neon",
                "google-generative-ai",
                "google",
                "gemini-4-neon",
            ),
            (
                "openai-codex/gpt-6.2-sol",
                "codex-responses",
                "openai-codex",
                "gpt-6.2-sol",
            ),
            (
                "openai-chatgpt/gpt-6.2-sol",
                RESPONSES,
                "openai",
                "gpt-6.2-sol",
            ),
            ("openai/gpt-5.5", RESPONSES, "openai", "gpt-5.5"),
            ("openai/gpt-4o", CHAT, "openai", "gpt-4o"),
            (
                "deepseek/deepseek-flash",
                CHAT,
                "deepseek",
                "deepseek-flash",
            ),
            ("glm/glm-4.6", CHAT, "glm", "glm-4.6"),
            ("kimi/kimi-k3", CHAT, "kimi", "kimi-k3"),
            ("minimax/MiniMax-M4", CHAT, "minimax", "MiniMax-M4"),
            ("xai/grok-4.7", CHAT, "xai", "grok-4.7"),
            ("ollama/qwen4:35b", CHAT, "ollama", "qwen4:35b"),
            ("llama-cpp/model", CHAT, "llama-cpp", "model"),
            ("mesh/qwen4:35b@studio", CHAT, "mesh", "qwen4:35b"),
            (
                "openai-compatible/vendor/model",
                CHAT,
                "openai-compatible",
                "vendor/model",
            ),
            ("fake-ok", CHAT, "fake", "fake-ok"),
            ("grok/grok-4.6", NATIVE, "grok", "grok-4.6"),
            ("cursor/auto", NATIVE, "cursor", "auto"),
            ("antigravity", NATIVE, "antigravity", "auto"),
            (
                "antigravity/gemini-4-hydrogen-medium",
                NATIVE,
                "antigravity",
                "gemini-4-hydrogen-medium",
            ),
        ] {
            let model = Model::from_selection(&selection(spec));
            assert_eq!(
                (&*model.api, &*model.provider, &*model.id, &*model.base_url),
                (api, provider, id, "http://route.example/v1"),
                "{spec}"
            );
            assert_eq!(
                (model.context_window, model.max_tokens),
                (456, 78),
                "{spec}"
            );
        }
    }

    /// The picker offers what the table has for a route, so the model on the wire
    /// needs the same.
    #[test]
    fn a_model_has_the_facts_of_its_route() {
        let routes = ocean_providers::model_routes();
        let unnamed = [
            "anthropic/claude-opus-7",
            "openai/gpt-9",
            "openai/gpt-next",
            "openai-chatgpt/gpt-next",
            "openai-codex/gpt-next",
            "kimi/kimi-k4",
            "ollama/qwen4:35b",
            "mesh/qwen4:35b@studio",
        ];
        for spec in routes.iter().map(|route| &*route.id).chain(unnamed) {
            let selection = selection(spec);
            let facts = model_facts(selection.provider.as_str(), &selection.model);
            let model = Model::from_selection(&selection);
            assert_eq!(
                (model.thinking, model.supports_images, model.cache),
                (facts.thinking, facts.images, facts.cache),
                "{spec}"
            );
        }
    }

    #[test]
    fn what_a_server_lists_replaces_what_ocean_assumed() {
        let mut model = Model::from_selection(&selection("openai-compatible/vendor/model"));
        let facts = |model: &Model| {
            let limits = (model.context_window, model.max_tokens);
            (limits, model.thinking, model.supports_images)
        };
        model.apply(&ListedModel::default());
        assert_eq!(facts(&model), ((456, 78), ThinkingLevels::default(), false));
        let thinking = ThinkingLevels::new(&[ThinkingLevel::Low, ThinkingLevel::High]);
        model.apply(&ListedModel {
            context_window: Some(32_768),
            longest_reply: Some(50),
            images: Some(true),
            thinking: Some(thinking),
            price: None,
        });
        assert_eq!(facts(&model), ((32_768, 50), thinking, true));
    }

    #[test]
    fn only_a_login_is_a_bearer_token() {
        let credential = |kind| ResolvedCredential {
            secret: ocean_providers::SecretString::new("secret").unwrap(),
            source: ocean_providers::CredentialSource::OceanAuthFile {
                path: "auth.json".into(),
            },
            kind,
        };
        let login = credential(CredentialKind::OAuthBearer);
        let key = credential(CredentialKind::ApiKey);
        assert_eq!(AuthMethod::of(Some(&login)), AuthMethod::Bearer);
        assert_eq!(AuthMethod::of(Some(&key)), AuthMethod::ApiKey);
        assert_eq!(AuthMethod::of(None), AuthMethod::ApiKey);
    }

    #[test]
    fn a_native_cli_total_is_no_reading_of_the_context() {
        for (api, expected) in [("anthropic", 900_000), ("native-cli", 0)] {
            let message = AssistantMessage {
                content: Vec::new(),
                api: api.into(),
                provider: String::new(),
                model: String::new(),
                usage: Usage {
                    total_tokens: 900_000,
                    ..Default::default()
                },
                stop_reason: StopReason::Stop,
                error_message: None,
                native_run: None,
                timestamp: 0,
            };
            assert_eq!(message.context_tokens(), expected, "{api}");
        }
    }

    fn assert_round_trip<T: Serialize + DeserializeOwned>(value: T, expected: Value) {
        let encoded = serde_json::to_value(&value).expect("serialize");
        assert_eq!(encoded, expected);
        let decoded = serde_json::from_value::<T>(encoded).expect("deserialize");
        assert_eq!(
            serde_json::to_value(decoded).expect("reserialize"),
            expected
        );
    }

    #[test]
    fn enum_and_content_wire_shapes() {
        assert_round_trip(ThinkingLevel::Xhigh, json!("xhigh"));
        assert_round_trip(ThinkingLevel::Max, json!("max"));
        assert_round_trip(AuthMethod::Bearer, json!("bearer"));
        assert_round_trip(
            Content::text("hello"),
            json!({"type":"text","text":"hello"}),
        );
        assert_round_trip(
            Content::Thinking {
                thinking: "hmm".into(),
                thinking_signature: Some("sig".into()),
            },
            json!({"type":"thinking","thinking":"hmm","thinking_signature":"sig"}),
        );
        assert_round_trip(
            Content::Image {
                data: "abc".into(),
                mime_type: "image/png".into(),
            },
            json!({"type":"image","data":"abc","mime_type":"image/png"}),
        );
        assert_round_trip(
            Tool {
                name: "search".into(),
                description: "Find pages".into(),
                parameters: json!({"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}),
            },
            json!({"name":"search","description":"Find pages","parameters":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}}),
        );
        assert_round_trip(
            Content::ToolCall {
                id: "c1".into(),
                name: "run".into(),
                arguments: json!({"x":1}),
                thought_signature: None,
            },
            json!({"type":"toolCall","id":"c1","name":"run","arguments":{"x":1}}),
        );
        assert_eq!(Content::text("hello").as_text(), Some("hello"));
        assert_eq!(
            Content::Image {
                data: "x".into(),
                mime_type: "image/png".into()
            }
            .as_text(),
            None
        );
        assert_eq!(
            serde_json::from_value::<Content>(json!({"type":"thinking","thinking":"hmm"})).unwrap(),
            Content::Thinking {
                thinking: "hmm".into(),
                thinking_signature: None
            }
        );
    }

    #[test]
    fn usage_stop_reason_and_message_wire_shapes() {
        assert_round_trip(
            Usage {
                input: 1,
                output: 2,
                cache_read: 3,
                cache_write: 4,
                reasoning: 5,
                total_tokens: 6,
            },
            json!({"input":1,"output":2,"cache_read":3,"cache_write":4,"reasoning":5,"total_tokens":6}),
        );
        assert_round_trip(StopReason::ToolUse, json!("toolUse"));
        assert_round_trip(
            Message::User {
                content: vec![Content::text("hi")],
                timestamp: 7,
            },
            json!({"role":"user","content":[{"type":"text","text":"hi"}],"timestamp":7}),
        );
        let assistant = AssistantMessage {
            content: vec![Content::text("ok")],
            api: "a".into(),
            provider: "p".into(),
            model: "m".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            native_run: None,
            timestamp: 8,
        };
        assert_round_trip(
            Message::Assistant(assistant),
            json!({"role":"assistant","content":[{"type":"text","text":"ok"}],"api":"a","provider":"p","model":"m","usage":{"input":0,"output":0,"cache_read":0,"cache_write":0,"reasoning":0,"total_tokens":0},"stop_reason":"stop","timestamp":8}),
        );
        let result = ToolResultMessage {
            tool_call_id: "c1".into(),
            tool_name: "run".into(),
            content: vec![],
            is_error: false,
            timestamp: 9,
        };
        assert_round_trip(
            Message::ToolResult(result),
            json!({"role":"toolResult","tool_call_id":"c1","tool_name":"run","content":[],"is_error":false,"timestamp":9}),
        );
    }

    #[test]
    fn documented_helpers() {
        assert_eq!(ToolChoice::Auto.as_str(), "auto");
        assert_eq!(ToolChoice::None.as_str(), "none");
        assert_eq!(ThinkingLevel::default(), ThinkingLevel::Off);
        assert_eq!(AuthMethod::default(), AuthMethod::ApiKey);
        assert!(now_ms() > 0);
        for id in ["kimi-k3", "kimi-k3.1-pro", "kimi-k3.1-pro-highspeed"] {
            let model = Model::openai_compat("kimi", id, "https://api.moonshot.ai/v1", 1, 1);
            assert!(model.supports_dynamic_tools(), "{id}");
        }
        let kimi = Model::openai_compat("kimi", "kimi-k3", "https://api.moonshot.ai/v1", 1, 1);
        for (mut model, field, value) in [
            (kimi.clone(), "base_url", "https://example.com/v1"),
            (kimi.clone(), "api", "other-api"),
            (kimi.clone(), "provider", "other-provider"),
        ] {
            match field {
                "base_url" => model.base_url = value.into(),
                "api" => model.api = value.into(),
                "provider" => model.provider = value.into(),
                _ => unreachable!(),
            }
            assert!(!model.supports_dynamic_tools(), "{field}");
        }
        for id in ["kimi-k2.6", "kimi-k30"] {
            let id = id.into();
            let model = Model { id, ..kimi.clone() };
            assert!(!model.supports_dynamic_tools(), "{}", model.id);
        }
        assert!(
            matches!(Message::user_text("hello"), Message::User { content, .. } if content == vec![Content::text("hello")])
        );
    }

    #[test]
    fn a_runtime_note_is_told_apart_from_what_a_person_sent() {
        let note = Message::runtime_note("3 more rounds.");
        assert!(
            matches!(&note, Message::User { content, .. } if *content == vec![Content::text("[Ocean runtime: 3 more rounds.]")])
        );
        assert!(note.is_runtime_note());
        let reloaded: Message =
            serde_json::from_value(serde_json::to_value(&note).unwrap()).unwrap();
        assert!(reloaded.is_runtime_note(), "a saved note is still one");

        for text in [
            "hello",
            "[TUI] [Ocean runtime: 3 more rounds.]",
            "[Ocean runtime: 3 more rounds.] What does this mean?",
        ] {
            assert!(!Message::user_text(text).is_runtime_note(), "{text}");
        }
        let with_picture = Message::User {
            content: vec![
                Content::text("[Ocean runtime: 3 more rounds.]"),
                Content::Image {
                    data: "AA==".into(),
                    mime_type: "image/png".into(),
                },
            ],
            timestamp: 0,
        };
        assert!(!with_picture.is_runtime_note());
    }
}
