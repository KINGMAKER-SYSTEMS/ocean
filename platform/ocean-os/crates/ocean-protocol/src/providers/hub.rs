//! Wire types for relaying model streams through the Ocean hub.

use serde::{Deserialize, Serialize};

use crate::types::{
    Context, DynamicToolDeclaration, Message, Model, StreamOptions, ThinkingLevel, Tool, ToolChoice,
};

pub const HUB_STREAM_PATH: &str = "/v1/hub/model-stream";
pub const ENV_HUB_CONNECT_TIMEOUT_SECS: &str = "OCEAN_HUB_CONNECT_TIMEOUT_SECS";
pub const DEFAULT_HUB_CONNECT_TIMEOUT_SECS: u64 = 5;
pub const MAX_EVENT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubStreamRequest {
    pub provider: String,
    pub model_id: String,
    pub api: String,
    pub base_url: String,
    pub reasoning: bool,
    pub supports_images: bool,
    pub context_window: u32,
    pub max_tokens: u32,
    pub context: HubContext,
    pub options: HubOptions,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubContext {
    pub system_prompt: Option<String>,
    pub messages: Vec<Message>,
    pub tools: Vec<Tool>,
    pub tool_choice: ToolChoice,
    pub dynamic_tool_declarations: Vec<DynamicToolDeclaration>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubOptions {
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    pub reasoning: Option<ThinkingLevel>,
    pub session_id: Option<String>,
}

impl HubStreamRequest {
    pub fn new(model: &Model, context: &Context, options: &StreamOptions) -> Self {
        Self {
            provider: model.provider.clone(),
            model_id: model.id.clone(),
            api: model.api.clone(),
            base_url: options
                .base_url
                .clone()
                .unwrap_or_else(|| model.base_url.clone()),
            reasoning: model.reasoning,
            supports_images: model.supports_images,
            context_window: model.context_window,
            max_tokens: model.max_tokens,
            context: HubContext {
                system_prompt: context.system_prompt.clone(),
                messages: context.messages.clone(),
                tools: context.tools.clone(),
                tool_choice: context.tool_choice,
                dynamic_tool_declarations: context.dynamic_tool_declarations.clone(),
            },
            options: HubOptions {
                temperature: options.temperature,
                max_tokens: options.max_tokens,
                reasoning: options.reasoning,
                session_id: options.session_id.clone(),
            },
        }
    }
}

impl From<(&Model, &Context, &StreamOptions)> for HubStreamRequest {
    fn from((model, context, options): (&Model, &Context, &StreamOptions)) -> Self {
        Self::new(model, context, options)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::types::{AssistantMessage, AssistantMessageEvent, StopReason, Usage};

    fn message() -> AssistantMessage {
        AssistantMessage {
            content: Vec::new(),
            api: "ocean-hub".into(),
            provider: "kimi".into(),
            model: "kimi-k3".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 0,
        }
    }

    #[test]
    fn assistant_message_events_round_trip_with_type_tags() {
        let events = vec![
            AssistantMessageEvent::NativeProgress {
                usage: Usage::default(),
            },
            AssistantMessageEvent::NativeToolStart {
                id: "1".into(),
                name: "shell".into(),
                arguments: json!({}),
            },
            AssistantMessageEvent::NativeToolEnd {
                id: "1".into(),
                name: "shell".into(),
                is_error: false,
            },
            AssistantMessageEvent::Start,
            AssistantMessageEvent::TextStart { content_index: 0 },
            AssistantMessageEvent::TextDelta {
                content_index: 0,
                delta: "a".into(),
            },
            AssistantMessageEvent::TextEnd {
                content_index: 0,
                content: "a".into(),
            },
            AssistantMessageEvent::ThinkingStart { content_index: 0 },
            AssistantMessageEvent::ThinkingDelta {
                content_index: 0,
                delta: "b".into(),
            },
            AssistantMessageEvent::ThinkingEnd {
                content_index: 0,
                content: "b".into(),
            },
            AssistantMessageEvent::ToolCallStart {
                content_index: 0,
                id: "2".into(),
                name: "read".into(),
            },
            AssistantMessageEvent::ToolCallDelta {
                content_index: 0,
                delta: "{}".into(),
            },
            AssistantMessageEvent::ToolCallEnd {
                content_index: 0,
                id: "2".into(),
                name: "read".into(),
                arguments: json!({}),
            },
            AssistantMessageEvent::Done {
                reason: StopReason::Stop,
                message: message(),
            },
            AssistantMessageEvent::Error {
                reason: StopReason::Error,
                error: message(),
            },
        ];

        for event in events {
            let encoded = serde_json::to_value(&event).expect("serialize event");
            assert!(encoded.get("type").and_then(Value::as_str).is_some());
            let decoded: AssistantMessageEvent =
                serde_json::from_value(encoded.clone()).expect("deserialize event");
            assert_eq!(
                serde_json::to_value(decoded).expect("reserialize event"),
                encoded
            );
        }
    }

    #[test]
    fn hub_request_excludes_local_transport_and_secret_fields() {
        let model = Model {
            id: "kimi-k3".into(),
            name: "Kimi K3".into(),
            api: "ocean-hub".into(),
            provider: "kimi".into(),
            base_url: "https://hub.example".into(),
            reasoning: true,
            supports_images: false,
            context_window: 262_144,
            max_tokens: 32_768,
        };
        let options = StreamOptions {
            api_key: Some("secret".into()),
            native_cli_authorized: true,
            native_cli_cwd: Some("/private/work".into()),
            headers: [("authorization".into(), "secret".into())].into(),
            ..StreamOptions::default()
        };

        let encoded =
            serde_json::to_value(HubStreamRequest::new(&model, &Context::default(), &options))
                .expect("serialize request");
        fn assert_safe_keys(value: &Value) {
            match value {
                Value::Object(object) => {
                    for (key, value) in object {
                        assert_ne!(key, "api_key");
                        assert!(!key.contains("native_cli"));
                        assert_ne!(key, "headers");
                        assert_safe_keys(value);
                    }
                }
                Value::Array(values) => values.iter().for_each(assert_safe_keys),
                _ => {}
            }
        }
        assert_safe_keys(&encoded);
        assert!(model.supports_dynamic_tools_via_hub());
    }
}
