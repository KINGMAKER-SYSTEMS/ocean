//! Answers that are data for Ocean and not words for a person.

use ocean_providers::is_local_route;
use serde_json::{json, Value};

/// A JSON object that an answer has to be. The schema lists every property as
/// required and allows no other one, as OpenAI wants it.
#[derive(Debug, Clone, PartialEq)]
pub struct AnswerShape {
    /// Letters, digits and `_`.
    pub name: &'static str,
    pub schema: Value,
}

impl AnswerShape {
    /// `response_format` of a chat completion, for the providers that are known to
    /// have it. Z.AI only takes the wish for JSON of any shape.
    pub(crate) fn chat_format(&self, provider: &str, base_url: &str) -> Option<Value> {
        if provider == "glm" {
            return Some(json!({"type": "json_object"}));
        }
        (provider == "openai" || is_local_route(provider, base_url)).then(|| {
            json!({
                "type": "json_schema",
                "json_schema": {"name": self.name, "schema": self.schema, "strict": true},
            })
        })
    }

    /// `text.format` of OpenAI's Responses API.
    pub(crate) fn responses_format(&self) -> Value {
        json!({"type": "json_schema", "name": self.name, "schema": self.schema, "strict": true})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_providers_with_the_feature_are_asked_for_it() {
        let shape = AnswerShape {
            name: "title",
            schema: json!({"type": "object"}),
        };
        let kind = |provider, base_url| {
            let format = shape.chat_format(provider, base_url)?;
            Some(format["type"].as_str().unwrap().to_owned())
        };
        let here = "http://127.0.0.1:8080/v1";
        for provider in ["ollama", "llama-cpp", "mesh", "openai", "openai-compatible"] {
            assert_eq!(kind(provider, here).as_deref(), Some("json_schema"));
        }
        assert_eq!(kind("glm", here).as_deref(), Some("json_object"));
        for provider in ["deepseek", "kimi", "openai-compatible"] {
            assert_eq!(kind(provider, "https://api.example.com/v1"), None);
        }
    }
}
