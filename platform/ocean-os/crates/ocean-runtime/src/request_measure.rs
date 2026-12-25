//! What a model request was made of, so a user can see what fills the window.

use ocean_protocol::{Content, Context, Message, Model, Tool, Usage};
use serde::Serialize;

use crate::agent_loop::image_tokens;

/// The usual size of a token, for a request no provider counted.
pub const BYTES_PER_TOKEN: usize = 4;

/// The parts of one answered request, in bytes, and the provider's count of the
/// whole, in tokens. No provider counts the parts.
#[derive(Debug, Clone, Default)]
pub struct RequestMeasure {
    pub system_prompt: usize,
    pub tools: usize,
    pub messages: MessageSizes,
    pub tools_offered: usize,
    pub tools_total: usize,
    pub messages_sent: usize,
    pub messages_total: usize,
    /// All zero when the provider did not report it.
    pub usage: Usage,
}

impl RequestMeasure {
    /// `tools` is every tool of the run, offered or not, and `messages_total`
    /// the length of the history `request` was cut from.
    pub(crate) fn of(
        request: &Context,
        model: &Model,
        tools: &[Tool],
        messages_total: usize,
        usage: Usage,
    ) -> Self {
        let offered: Vec<&Tool> = request
            .tools
            .iter()
            .chain(
                request
                    .dynamic_tool_declarations
                    .iter()
                    .flat_map(|d| &d.tools),
            )
            .collect();
        let held_back = tools
            .iter()
            .filter(|tool| offered.iter().all(|offered| offered.name != tool.name))
            .count();
        Self {
            system_prompt: request.system_prompt.as_ref().map_or(0, String::len),
            tools: offered.iter().map(json_size).sum(),
            messages: MessageSizes::of(&request.messages, model.supports_images),
            tools_offered: offered.len(),
            tools_total: offered.len() + held_back,
            messages_sent: request.messages.len(),
            messages_total,
            usage,
        }
    }
}

/// The size of a message list in bytes, by what the messages hold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MessageSizes {
    /// What was said, by either side.
    pub conversation: usize,
    /// Tool calls and their results.
    pub tool_use: usize,
    /// What the images cost by [`image_tokens`]; their length says little.
    pub images: usize,
}

impl MessageSizes {
    pub fn of(messages: &[Message], sends_images: bool) -> Self {
        let mut sizes = Self::default();
        for message in messages {
            let (content, is_result) = match message {
                Message::User { content, .. } => (content, false),
                Message::Assistant(message) => (&message.content, false),
                Message::ToolResult(message) => (&message.content, true),
            };
            for part in content {
                match part {
                    Content::Text { text } if is_result => sizes.tool_use += text.len(),
                    Content::Text { text } => sizes.conversation += text.len(),
                    Content::Thinking { thinking, .. } => sizes.conversation += thinking.len(),
                    Content::ToolCall {
                        name, arguments, ..
                    } => sizes.tool_use += name.len() + json_size(arguments),
                    Content::Image { data, .. } => {
                        sizes.images += image_tokens(data.len(), sends_images) * BYTES_PER_TOKEN
                    }
                }
            }
        }
        sizes
    }
}

fn json_size(value: &impl Serialize) -> usize {
    serde_json::to_string(value).map_or(0, |json| json.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_protocol::{
        AssistantMessage, DynamicToolDeclaration, StopReason, ToolChoice, ToolResultMessage,
    };
    use serde_json::json;

    fn assistant(content: Vec<Content>) -> Message {
        Message::Assistant(AssistantMessage {
            content,
            api: "fake".into(),
            provider: "fake".into(),
            model: "fake".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            native_run: None,
            timestamp: 1,
        })
    }

    #[test]
    fn messages_count_by_what_they_hold_and_nothing_else() {
        let sizes = MessageSizes::of(
            &[
                Message::user_text("12345"),
                assistant(vec![
                    Content::Thinking {
                        thinking: "1234".into(),
                        thinking_signature: Some("not counted".into()),
                    },
                    Content::text("123"),
                    Content::ToolCall {
                        id: "not counted".into(),
                        name: "read".into(),
                        arguments: json!({"path": "a"}),
                        thought_signature: None,
                    },
                ]),
                Message::ToolResult(ToolResultMessage {
                    tool_call_id: "not counted".into(),
                    tool_name: "read".into(),
                    content: vec![Content::text("1234567")],
                    is_error: false,
                    timestamp: 1,
                }),
            ],
            true,
        );
        assert_eq!(
            sizes,
            MessageSizes {
                conversation: 5 + 4 + 3,
                tool_use: "read".len() + r#"{"path":"a"}"#.len() + 7,
                images: 0,
            }
        );
    }

    #[test]
    fn an_image_counts_by_its_cost_and_not_by_its_length() {
        let shot = assistant(vec![Content::Image {
            data: "x".repeat(4_000_000),
            mime_type: "image/png".into(),
        }]);
        let shown = MessageSizes::of(std::slice::from_ref(&shot), true).images;
        assert_eq!(shown, image_tokens(4_000_000, true) * BYTES_PER_TOKEN);
        assert!(shown < 100_000, "{shown}");
        assert!(MessageSizes::of(&[shot], false).images < shown);
    }

    #[test]
    fn tools_count_as_offered_out_of_all_the_run_has() {
        let tool = |name: &str| Tool {
            name: name.into(),
            description: "d".repeat(100),
            parameters: json!({"type": "object"}),
        };
        let all = ["read", "write", "bash"].map(tool);
        let measure = |tools: &[&str], declared: &[&str]| {
            let request = Context {
                system_prompt: Some("12345678".into()),
                messages: vec![Message::user_text("hi")],
                tools: tools.iter().map(|name| tool(name)).collect(),
                dynamic_tool_declarations: vec![DynamicToolDeclaration {
                    tools: declared.iter().map(|name| tool(name)).collect(),
                    before_message: 0,
                }],
                tool_choice: ToolChoice::Auto,
            };
            let model = Model::anthropic_claude_sonnet_4_6();
            RequestMeasure::of(&request, &model, &all, 9, Usage::default())
        };

        let first = measure(&["read", "search_tools"], &[]);
        assert_eq!((first.tools_offered, first.tools_total), (2, 4));
        assert_eq!((first.messages_sent, first.messages_total), (1, 9));
        assert_eq!(first.system_prompt, 8);

        let declared = measure(&["read", "search_tools"], &["bash"]);
        assert_eq!((declared.tools_offered, declared.tools_total), (3, 4));
        assert_eq!(
            declared.tools,
            first.tools + json_size(&tool("bash")),
            "a tool declared later in the transcript is offered too"
        );

        let none = measure(&[], &[]);
        assert_eq!((none.tools_offered, none.tools_total), (0, 3));
        assert_eq!(none.tools, 0);
    }
}
