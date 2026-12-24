use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingLevel {
    #[default]
    Off,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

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
    #[serde(default = "now_ms")]
    pub timestamp: i64,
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

#[derive(Debug, Clone, Default)]
pub struct StreamOptions {
    /// Native CLI execution is disabled unless the agent checked an explicit
    /// daemon-owned skip-all policy. Not inferred from tool schemas or API keys.
    pub native_cli_authorized: bool,
    pub native_cli_cwd: Option<std::path::PathBuf>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    pub api_key: Option<String>,
    /// Canonical Ocean credential authority for real-turn readiness observations.
    pub readiness_provider: Option<String>,
    /// Optional persistence seam; standalone protocol users remain side-effect free.
    pub readiness_observer: Option<crate::ReadinessObserver>,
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
    pub reasoning: bool,
    /// Whether the model's API accepts image content parts. When false the
    /// encoders degrade `Content::Image` to a short text placeholder instead
    /// of emitting `image_url` parts — strict text-only OpenAI-compatible
    /// backends (DeepSeek, Kimi, MiniMax) reject unknown content variants with
    /// a 400, which permanently bricks any session whose history contains an
    /// image (OCEAN-386).
    pub supports_images: bool,
    pub context_window: u32,
    pub max_tokens: u32,
}

impl Model {
    /// Whether this is the Kimi K3 route delegated through the Ocean hub.
    pub fn supports_dynamic_tools_via_hub(&self) -> bool {
        self.api == "ocean-hub" && self.provider == "kimi" && self.id == "kimi-k3"
    }

    /// Whether this exact route supports request-scoped dynamic tool
    /// declarations. Moonshot currently exposes the message shape only on K3;
    /// K2.x rejects it during tokenization.
    pub fn supports_dynamic_tools(&self) -> bool {
        self.api == "openai-completions"
            && self.provider == "kimi"
            && self.id == "kimi-k3"
            && self.base_url.trim_end_matches('/') == "https://api.moonshot.ai/v1"
    }

    /// The prompt size, in tokens, above which the whole request costs more, for
    /// models that are priced by prompt length. Sources (read 2026-12-24):
    /// <https://platform.claude.com/docs/en/about-claude/pricing#long-context-pricing>,
    /// <https://developers.openai.com/api/docs/pricing> and
    /// <https://docs.x.ai/developers/pricing>.
    pub fn long_prompt_price_step(&self) -> Option<u32> {
        match self.provider.as_str() {
            "openai" if self.context_window == 1_050_000 => Some(272_000),
            "xai" => Some(200_000),
            _ if self.id.ends_with("haiku-5-5") => Some(100_000),
            _ => None,
        }
    }

    /// Anthropic Claude Sonnet 5 — current Sonnet generation. Verified live
    /// against api.anthropic.com (2026-07-08): the undated id is recognized on
    /// both API-key and Claude-subscription OAuth auth.
    /// Kimi CODING SUBSCRIPTION K3 — the "kimi code" plan model, spoken over the
    /// Anthropic Messages wire at api.kimi.com/coding (verified live). Uses the
    /// anthropic-messages path so it reuses Ocean's Claude request/stream/thinking
    /// handling; auth is x-api-key with the subscription key (TASK-19).
    pub fn kimi_coding_k3(
        base_url: impl Into<String>,
        context_window: u32,
        max_tokens: u32,
    ) -> Self {
        Self {
            id: "k3.1-pro".into(),
            name: "Kimi K3.1 Pro (coding plan)".into(),
            api: "anthropic-messages".into(),
            provider: "kimi-coding".into(),
            base_url: base_url.into(),
            reasoning: true,
            supports_images: true,
            context_window,
            max_tokens,
        }
    }

    pub fn anthropic_claude_sonnet_5() -> Self {
        Self {
            id: "claude-sonnet-5".into(),
            name: "Claude Sonnet 5".into(),
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            base_url: "https://api.anthropic.com".into(),
            reasoning: true,
            supports_images: true,
            context_window: 200_000,
            max_tokens: 16_384,
        }
    }

    pub fn anthropic_claude_opus_5_6() -> Self {
        Self {
            id: "claude-opus-5-6".into(),
            name: "Claude Opus 5.6".into(),
            context_window: 1_000_000,
            max_tokens: 128_000,
            ..Self::anthropic_claude_opus_5()
        }
    }

    pub fn anthropic_claude_sonnet_5_6() -> Self {
        Self {
            id: "claude-sonnet-5-6".into(),
            name: "Claude Sonnet 5.6".into(),
            context_window: 1_000_000,
            max_tokens: 128_000,
            ..Self::anthropic_claude_sonnet_5()
        }
    }

    pub fn anthropic_claude_opus_5_5() -> Self {
        Self {
            id: "claude-opus-5-5".into(),
            name: "Claude Opus 5.5".into(),
            context_window: 1_000_000,
            max_tokens: 128_000,
            ..Self::anthropic_claude_opus_5()
        }
    }

    pub fn anthropic_claude_sonnet_5_5() -> Self {
        Self {
            id: "claude-sonnet-5-5".into(),
            name: "Claude Sonnet 5.5".into(),
            context_window: 1_000_000,
            max_tokens: 128_000,
            ..Self::anthropic_claude_sonnet_5()
        }
    }

    /// Anthropic Claude Opus 5 — current Opus generation (2026-07 release).
    pub fn anthropic_claude_opus_5() -> Self {
        Self {
            id: "claude-opus-5".into(),
            name: "Claude Opus 5".into(),
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            base_url: "https://api.anthropic.com".into(),
            reasoning: true,
            supports_images: true,
            context_window: 200_000,
            max_tokens: 16_384,
        }
    }

    /// Anthropic Claude Opus 4.8 — previous Opus generation (retired from the
    /// menu at the Opus 5 release; stays routable for pinned sessions).
    pub fn anthropic_claude_opus_4_8() -> Self {
        Self {
            id: "claude-opus-4-8".into(),
            name: "Claude Opus 4.8".into(),
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            base_url: "https://api.anthropic.com".into(),
            reasoning: true,
            supports_images: true,
            context_window: 200_000,
            max_tokens: 16_384,
        }
    }

    /// Anthropic Claude Haiku 4.5 — current Haiku generation (verified
    /// 2026-07-08; the undated alias resolves).
    pub fn anthropic_claude_haiku_4_5() -> Self {
        Self {
            id: "claude-haiku-4-5".into(),
            name: "Claude Haiku 4.5".into(),
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            base_url: "https://api.anthropic.com".into(),
            reasoning: true,
            supports_images: true,
            context_window: 200_000,
            max_tokens: 16_384,
        }
    }

    /// Anthropic Claude Fable 5.2 (2026-11). 1M input / 128K output, adaptive
    /// thinking only (rejects `disabled` and `temperature`; verified live).
    pub fn anthropic_claude_fable_5_2() -> Self {
        Self {
            id: "claude-fable-5-2".into(),
            name: "Claude Fable 5.2".into(),
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            base_url: "https://api.anthropic.com".into(),
            reasoning: true,
            supports_images: true,
            context_window: 1_000_000,
            max_tokens: 128_000,
        }
    }

    /// Anthropic Claude Haiku 5.5 (2026-10). 1M input / 128K output, adaptive
    /// thinking that can be disabled (verified live 2026-11-13).
    pub fn anthropic_claude_haiku_5_5() -> Self {
        Self {
            id: "claude-haiku-5-5".into(),
            name: "Claude Haiku 5.5".into(),
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            base_url: "https://api.anthropic.com".into(),
            reasoning: true,
            supports_images: true,
            context_window: 1_000_000,
            max_tokens: 128_000,
        }
    }

    /// Anthropic Claude Fable 5.1 — demanding reasoning and long-horizon
    /// agentic work, with the current 1M input / 128K output limits.
    pub fn anthropic_claude_fable_5_1() -> Self {
        Self {
            id: "claude-fable-5-1".into(),
            name: "Claude Fable 5.1".into(),
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            base_url: "https://api.anthropic.com".into(),
            reasoning: true,
            supports_images: true,
            context_window: 1_000_000,
            max_tokens: 128_000,
        }
    }

    /// Anthropic Claude Fable 5 (legacy; retained for pinned sessions).
    pub fn anthropic_claude_fable_5() -> Self {
        Self {
            id: "claude-fable-5".into(),
            name: "Claude Fable 5".into(),
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            base_url: "https://api.anthropic.com".into(),
            reasoning: true,
            supports_images: true,
            context_window: 200_000,
            max_tokens: 16_384,
        }
    }

    /// Anthropic Claude Sonnet 4.6 (LEGACY — kept so sessions pinned to the
    /// old id still resolve; not in the public model menu).
    pub fn anthropic_claude_sonnet_4_6() -> Self {
        Self {
            id: "claude-sonnet-4-6".into(),
            name: "Claude Sonnet 4.6".into(),
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            base_url: "https://api.anthropic.com".into(),
            reasoning: true,
            supports_images: true,
            context_window: 200_000,
            max_tokens: 8_192,
        }
    }

    pub fn anthropic_claude_opus_4_7() -> Self {
        Self {
            id: "claude-opus-4-7".into(),
            name: "Claude Opus 4.7".into(),
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            base_url: "https://api.anthropic.com".into(),
            reasoning: true,
            supports_images: true,
            context_window: 200_000,
            max_tokens: 8_192,
        }
    }

    pub fn openai_gpt_4o_mini() -> Self {
        Self {
            id: "gpt-4o-mini".into(),
            name: "GPT-4o mini".into(),
            api: "openai-completions".into(),
            provider: "openai".into(),
            base_url: "https://api.openai.com/v1".into(),
            reasoning: false,
            supports_images: true,
            context_window: 128_000,
            max_tokens: 16_384,
        }
    }

    pub fn openai_gpt_4o() -> Self {
        Self {
            id: "gpt-4o".into(),
            name: "GPT-4o".into(),
            api: "openai-completions".into(),
            provider: "openai".into(),
            base_url: "https://api.openai.com/v1".into(),
            reasoning: false,
            supports_images: true,
            context_window: 128_000,
            max_tokens: 16_384,
        }
    }

    /// Any current Gemini id on the v1beta generativelanguage surface.
    pub fn gemini(id: impl Into<String>, context_window: u32, max_tokens: u32) -> Self {
        let id = id.into();
        Self {
            name: id.clone(),
            id,
            api: "google-generative-ai".into(),
            provider: "google".into(),
            base_url: "https://generativelanguage.googleapis.com".into(),
            reasoning: false,
            supports_images: true,
            context_window,
            max_tokens,
        }
    }

    pub fn gemini_2_0_flash() -> Self {
        Self {
            id: "gemini-2.0-flash".into(),
            name: "Gemini 2.0 Flash".into(),
            api: "google-generative-ai".into(),
            provider: "google".into(),
            base_url: "https://generativelanguage.googleapis.com".into(),
            reasoning: false,
            supports_images: true,
            context_window: 1_000_000,
            max_tokens: 8_192,
        }
    }

    /// Official OpenAI Responses API authenticated by an API key.
    pub fn openai_responses(
        id: impl Into<String>,
        base_url: impl Into<String>,
        context_window: u32,
        max_tokens: u32,
    ) -> Self {
        let id = id.into();
        Self {
            name: id.clone(),
            id,
            api: "openai-responses".into(),
            provider: "openai".into(),
            base_url: base_url.into(),
            reasoning: true,
            supports_images: true,
            context_window,
            max_tokens,
        }
    }

    /// Codex (Responses API) over a ChatGPT/Codex OAuth subscription token.
    /// Used for `gpt-5.x` driven without an API key.
    pub fn codex(id: impl Into<String>, context_window: u32, max_tokens: u32) -> Self {
        let id = id.into();
        Self {
            name: id.clone(),
            id,
            api: "codex-responses".into(),
            provider: "openai-codex".into(),
            base_url: "https://chatgpt.com/backend-api/codex".into(),
            reasoning: true,
            supports_images: true,
            context_window,
            max_tokens,
        }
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
        let id = id.into();
        Self {
            name: id.clone(),
            id,
            api: "openai-completions".into(),
            provider: provider.into(),
            base_url: base_url.into(),
            reasoning: false,
            // Text-only by default: the compat lane serves DeepSeek / Kimi /
            // MiniMax / custom gateways, none of which take image parts. A
            // caller that KNOWS its compat endpoint is vision-capable flips
            // this after construction.
            supports_images: false,
            context_window,
            max_tokens,
        }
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
    fn long_prompt_price_step_follows_the_route_and_the_model() {
        let compat = |provider, window| {
            Model::openai_compat(provider, "m", "http://localhost", window, 8_000)
                .long_prompt_price_step()
        };
        assert_eq!(compat("openai", 1_050_000), Some(272_000));
        assert_eq!(compat("openai", 128_000), None);
        assert_eq!(compat("openai-codex", 1_050_000), None, "a plan");
        assert_eq!(compat("xai", 500_000), Some(200_000));
        assert_eq!(
            Model::anthropic_claude_haiku_5_5().long_prompt_price_step(),
            Some(100_000)
        );
        assert_eq!(
            Model::anthropic_claude_haiku_4_5().long_prompt_price_step(),
            None
        );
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
    fn supports_dynamic_tools_via_hub_requires_exact_kimi_k3_route() {
        for (api, provider, id, expected) in [
            ("ocean-hub", "kimi", "kimi-k3", true),
            ("ocean-hub", "kimi", "kimi-k2.5", false),
            ("ocean-hub", "moonshot", "kimi-k3", false),
            ("openai-completions", "kimi", "kimi-k3", false),
        ] {
            let model = Model {
                api: api.into(),
                provider: provider.into(),
                id: id.into(),
                name: String::new(),
                base_url: String::new(),
                reasoning: false,
                supports_images: false,
                context_window: 0,
                max_tokens: 0,
            };
            assert_eq!(
                model.supports_dynamic_tools_via_hub(),
                expected,
                "{api}/{provider}/{id}"
            );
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
        let kimi_coding = Model::kimi_coding_k3("https://example.com/coding", 123, 45);
        assert_eq!(
            (
                kimi_coding.id.as_str(),
                kimi_coding.provider.as_str(),
                kimi_coding.api.as_str(),
                kimi_coding.base_url.as_str(),
                kimi_coding.context_window,
                kimi_coding.max_tokens,
            ),
            (
                "k3.1-pro",
                "kimi-coding",
                "anthropic-messages",
                "https://example.com/coding",
                123,
                45
            )
        );
        let kimi = Model::openai_compat("kimi", "kimi-k3", "https://api.moonshot.ai/v1", 1, 1);
        assert!(kimi.supports_dynamic_tools());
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
        assert!(!Model {
            id: "kimi-k2".into(),
            ..kimi.clone()
        }
        .supports_dynamic_tools());
        let gemini = Model::gemini("gem-custom", 123, 45);
        assert_eq!(
            (
                gemini.api.as_str(),
                gemini.provider.as_str(),
                gemini.id.as_str(),
                gemini.context_window,
                gemini.max_tokens
            ),
            ("google-generative-ai", "google", "gem-custom", 123, 45)
        );
        let codex = Model::codex("codex-custom", 456, 78);
        assert_eq!(
            (
                codex.api.as_str(),
                codex.provider.as_str(),
                codex.id.as_str(),
                codex.context_window,
                codex.max_tokens
            ),
            ("codex-responses", "openai-codex", "codex-custom", 456, 78)
        );
        let compat = Model::openai_compat("vendor", "model-x", "https://example.com/v1", 789, 12);
        assert_eq!(
            (
                compat.api.as_str(),
                compat.provider.as_str(),
                compat.id.as_str(),
                compat.base_url.as_str(),
                compat.context_window,
                compat.max_tokens
            ),
            (
                "openai-completions",
                "vendor",
                "model-x",
                "https://example.com/v1",
                789,
                12
            )
        );
        let gemini_flash = Model::gemini_2_0_flash();
        assert_eq!(
            (
                gemini_flash.id.as_str(),
                gemini_flash.api.as_str(),
                gemini_flash.provider.as_str()
            ),
            ("gemini-2.0-flash", "google-generative-ai", "google")
        );
        assert_eq!(Model::openai_gpt_4o().api, "openai-completions");
        assert_eq!(Model::openai_gpt_4o_mini().api, "openai-completions");
        let responses =
            Model::openai_responses("resp-custom", "https://api.openai.com/v1", 321, 54);
        assert_eq!(
            (
                responses.api.as_str(),
                responses.provider.as_str(),
                responses.id.as_str(),
                responses.base_url.as_str(),
                responses.context_window,
                responses.max_tokens
            ),
            (
                "openai-responses",
                "openai",
                "resp-custom",
                "https://api.openai.com/v1",
                321,
                54
            )
        );
        assert_eq!(Model::anthropic_claude_sonnet_5().api, "anthropic-messages");
        assert_eq!(Model::anthropic_claude_opus_5_5().api, "anthropic-messages");
        assert_eq!(
            Model::anthropic_claude_sonnet_5_5().api,
            "anthropic-messages"
        );
        assert_eq!(Model::anthropic_claude_opus_5().api, "anthropic-messages");
        assert_eq!(Model::anthropic_claude_opus_4_8().api, "anthropic-messages");
        assert_eq!(
            Model::anthropic_claude_haiku_4_5().api,
            "anthropic-messages"
        );
        assert_eq!(
            Model::anthropic_claude_fable_5_2().api,
            "anthropic-messages"
        );
        assert_eq!(
            Model::anthropic_claude_haiku_5_5().api,
            "anthropic-messages"
        );
        assert_eq!(
            Model::anthropic_claude_fable_5_1().api,
            "anthropic-messages"
        );
        assert_eq!(Model::anthropic_claude_fable_5().api, "anthropic-messages");
        assert_eq!(
            Model::anthropic_claude_sonnet_4_6().api,
            "anthropic-messages"
        );
        assert_eq!(Model::anthropic_claude_opus_4_7().api, "anthropic-messages");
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
