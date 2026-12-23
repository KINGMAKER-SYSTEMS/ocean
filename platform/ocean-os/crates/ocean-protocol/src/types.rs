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

impl Message {
    pub fn user_text(s: impl Into<String>) -> Self {
        Message::User {
            content: vec![Content::text(s)],
            timestamp: now_ms(),
        }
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
    /// Whether the model takes pictures. When false the encoders send a short
    /// note in the place of each one: a model that takes none answers 400, and
    /// would do so for every later request of the same chat (OCEAN-386).
    pub supports_images: bool,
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

    /// A model of the Kimi Code plan, spoken over the Anthropic Messages wire at
    /// api.kimi.com/coding. It reuses Ocean's Claude request/stream/thinking
    /// handling; auth is x-api-key with the subscription key (TASK-19).
    pub fn kimi_coding(
        id: impl Into<String>,
        base_url: impl Into<String>,
        context_window: u32,
        max_tokens: u32,
    ) -> Self {
        Self {
            provider: "kimi-coding".into(),
            base_url: base_url.into(),
            ..Self::claude(id, context_window, max_tokens)
        }
    }

    /// A Claude model on the Messages API.
    pub fn claude(id: impl Into<String>, context_window: u32, max_tokens: u32) -> Self {
        let id = id.into();
        Self {
            name: id.clone(),
            id,
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            base_url: "https://api.anthropic.com".into(),
            reasoning: true,
            supports_images: true,
            context_window,
            max_tokens,
        }
    }

    pub fn anthropic_claude_sonnet_4_6() -> Self {
        Self::claude("claude-sonnet-4-6", 1_000_000, 128_000)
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

    /// Any current Gemini id on the v1beta generativelanguage surface. All of
    /// them think.
    pub fn gemini(id: impl Into<String>, context_window: u32, max_tokens: u32) -> Self {
        let id = id.into();
        Self {
            name: id.clone(),
            id,
            api: "google-generative-ai".into(),
            provider: "google".into(),
            base_url: "https://generativelanguage.googleapis.com".into(),
            reasoning: true,
            supports_images: true,
            context_window,
            max_tokens,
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
    /// Used for the GPT models that run without an API key.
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
            // A caller that knows the model takes pictures sets this.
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
        let kimi_coding = Model::kimi_coding("k3-custom", "https://example.com/coding", 123, 45);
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
                "k3-custom",
                "kimi-coding",
                "anthropic-messages",
                "https://example.com/coding",
                123,
                45
            )
        );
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
        let claude = Model::claude("claude-custom", 654, 32);
        assert_eq!(
            (
                claude.api.as_str(),
                claude.provider.as_str(),
                claude.id.as_str(),
                claude.context_window,
                claude.max_tokens
            ),
            ("anthropic-messages", "anthropic", "claude-custom", 654, 32)
        );
        assert!(
            matches!(Message::user_text("hello"), Message::User { content, .. } if content == vec![Content::text("hello")])
        );
    }
}
