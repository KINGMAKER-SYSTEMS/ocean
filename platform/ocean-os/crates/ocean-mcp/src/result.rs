//! What a `tools/call` returned, on Ocean's content model.

use base64::Engine;
use ocean_protocol::Content;
use ocean_runtime::ToolFile;
use serde_json::Value;

/// Result of a `tools/call`.
#[derive(Debug, Clone)]
pub struct McpCallResult {
    /// Text and images. Links, embedded text and structured data are text here.
    pub content: Vec<Content>,
    /// Audio and embedded files.
    pub files: Vec<ToolFile>,
    /// The server's `isError` flag (tool-execution error, distinct from a
    /// protocol error which surfaces as `Err`).
    pub is_error: bool,
}

/// Total bytes of TEXT content retained per MCP tool call. Servers are
/// third-party processes — a rogue or verbose one can return a response of any
/// size, and pre-cap that arrived as one unbounded `String` in daemon RAM (the
/// transcript cap only bounds what the MODEL re-reads, not what the daemon
/// holds or ships over SSE). Text past the cap is dropped with a loud marker;
/// 2 MiB matches the bash/web_fetch output caps.
const MAX_TEXT_BYTES_PER_CALL: usize = 2 * 1024 * 1024;

impl McpCallResult {
    pub(crate) fn from_wire(tool: &str, result: &Value) -> Self {
        let mut mapped = Mapped {
            text_budget: Some(MAX_TEXT_BYTES_PER_CALL),
            ..Mapped::default()
        };
        let blocks = result.get("content").and_then(Value::as_array);
        for block in blocks.into_iter().flatten() {
            mapped.block(tool, block);
        }
        // A server should repeat structured data as text, but need not.
        if let Some(data) = result.get("structuredContent").filter(|v| !v.is_null()) {
            if !mapped.has_json(data) {
                mapped.text(&data.to_string());
            }
        }
        Self {
            content: mapped.content,
            files: mapped.files,
            is_error: result.get("isError") == Some(&Value::Bool(true)),
        }
    }

    /// All text blocks as one text. Used for the error path (the model
    /// surfaces a tool error as a string) and for callers that only want text.
    pub fn text(&self) -> String {
        self.content.iter().filter_map(Content::as_text).collect()
    }
}

#[derive(Default)]
struct Mapped {
    content: Vec<Content>,
    files: Vec<ToolFile>,
    /// Bytes of text still accepted; `None` once the cap was hit.
    text_budget: Option<usize>,
}

impl Mapped {
    fn block(&mut self, tool: &str, block: &Value) {
        let Some(kind) = string(block, "type") else {
            return;
        };
        let known = match kind {
            "text" => string(block, "text").map(|text| self.text(text)),
            "image" => string(block, "data").map(|data| {
                self.content.push(Content::Image {
                    data: data.to_string(),
                    mime_type: string(block, "mimeType").unwrap_or("image/png").to_string(),
                })
            }),
            "audio" => self.file("audio", block, "data"),
            "resource_link" => link(block).map(|link| self.text(&link)),
            "resource" => block
                .get("resource")
                .and_then(|resource| self.resource(resource)),
            _ => None,
        };
        if known.is_none() {
            let kind = token(kind);
            tracing::warn!(tool, %kind, "MCP tool returned a content block that cannot be read");
            self.text(&format!(
                "[{kind} content omitted: malformed or of an unknown kind]"
            ));
        }
    }

    fn resource(&mut self, resource: &Value) -> Option<()> {
        let uri = string(resource, "uri").unwrap_or_default();
        if let Some(text) = string(resource, "text") {
            self.text(&format!("[resource {uri}]\n{text}"));
            return Some(());
        }
        let path = uri.split(['?', '#']).next().unwrap_or_default();
        let name = path.trim_end_matches('/').rsplit('/').next();
        self.file(name.unwrap_or_default(), resource, "blob")
    }

    fn file(&mut self, name: &str, holder: &Value, data: &str) -> Option<()> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(string(holder, data)?)
            .ok()?;
        self.files.push(ToolFile {
            name: name.to_string(),
            mime_type: string(holder, "mimeType")
                .unwrap_or("application/octet-stream")
                .to_string(),
            bytes,
        });
        Some(())
    }

    fn text(&mut self, text: &str) {
        let Some(budget) = self.text_budget else {
            return;
        };
        // Some providers refuse a request with a block that shows nothing.
        if text.trim().is_empty() {
            return;
        }
        if text.len() <= budget {
            // Also for the line break that `push_line` may put before it.
            self.text_budget = Some((budget - text.len()).saturating_sub(1));
            Content::push_line(&mut self.content, text);
            return;
        }
        self.text_budget = None;
        // Cut on a char boundary at the remaining budget.
        let mut cut = budget;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        Content::push_line(&mut self.content, &text[..cut]);
        Content::push_line(
            &mut self.content,
            format!(
                "[MCP result capped at {MAX_TEXT_BYTES_PER_CALL} bytes of text; remainder dropped]"
            ),
        );
        tracing::warn!("MCP tool text result exceeded the per-call cap; truncated");
    }

    fn has_json(&self, data: &Value) -> bool {
        self.content
            .iter()
            .filter_map(|content| content.as_text())
            .any(|text| serde_json::from_str::<Value>(text).is_ok_and(|text| text == *data))
    }
}

/// One line for a link the server returned: where it leads and what it is.
fn link(block: &Value) -> Option<String> {
    let uri = string(block, "uri")?;
    let name = string(block, "title").or_else(|| string(block, "name"));
    let mut line = format!("[link] {}: {uri}", name.unwrap_or("resource"));
    if let Some(mime) = string(block, "mimeType") {
        line.push_str(&format!(" ({mime})"));
    }
    if let Some(description) = string(block, "description") {
        line.push_str(&format!(" - {description}"));
    }
    Some(line)
}

/// A word chosen by the server, fit to stand inside a sentence of Ocean's.
pub(crate) fn token(word: &str) -> String {
    word.chars()
        .filter(|c| c.is_ascii_alphanumeric() || "/_-.".contains(*c))
        .take(64)
        .collect()
}

fn string<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn content(blocks: &[Value]) -> Vec<Content> {
        McpCallResult::from_wire("t", &json!({ "content": blocks })).content
    }

    fn text_of(result: Value) -> String {
        McpCallResult::from_wire("t", &result).text()
    }

    #[test]
    fn structured_data_is_text_when_no_text_repeats_it() {
        let data = json!({"temperature": 22.5, "city": "Oslo"});
        for content in [json!([]), json!([{"type": "text", "text": "Weather:"}])] {
            let text = text_of(json!({"content": content, "structuredContent": data}));
            let last = text.lines().last().unwrap();
            assert_eq!(serde_json::from_str::<Value>(last).unwrap(), data);
        }
        assert!(text_of(json!({"structuredContent": data})).contains("Oslo"));

        // The usual server repeats it, in its own layout. Once is enough.
        let repeated = serde_json::to_string_pretty(&data).unwrap();
        let blocks = json!([{"type": "text", "text": repeated}]);
        let text = text_of(json!({"content": blocks, "structuredContent": data}));
        assert_eq!(text, repeated);
    }

    #[test]
    fn links_and_embedded_text_reach_the_model() {
        let blocks = [
            json!({"type": "resource_link", "uri": "file:///a/main.rs", "name": "main.rs",
                "description": "Entry point", "mimeType": "text/x-rust"}),
            json!({"type": "resource", "resource": {
                "uri": "file:///a/notes.md", "mimeType": "text/markdown", "text": "remember"}}),
        ];
        let content = content(&blocks);
        assert_eq!(
            content[0].as_text(),
            Some("[link] main.rs: file:///a/main.rs (text/x-rust) - Entry point")
        );
        assert_eq!(
            content[1].as_text(),
            Some("\n[resource file:///a/notes.md]\nremember")
        );
    }

    #[test]
    fn every_text_of_a_result_is_on_lines_of_its_own() {
        let result = McpCallResult::from_wire(
            "t",
            &json!({
                "content": [
                    {"type": "text", "text": "Found two:"},
                    {"type": "resource_link", "uri": "https://host/r", "name": "Report"},
                    {"type": "image", "data": "aGk="},
                    {"type": "text", "text": "\n"},
                    {"type": "text", "text": "Done"},
                ],
                "structuredContent": {"found": 2},
            }),
        );
        let lines = "Found two:\n[link] Report: https://host/r\nDone\n{\"found\":2}";
        assert_eq!(result.text(), lines);
        assert_eq!(result.content.len(), 5, "no block without text");
    }

    #[test]
    fn audio_and_embedded_files_keep_their_bytes() {
        let result = McpCallResult::from_wire(
            "t",
            &json!({"content": [
                {"type": "audio", "data": "AP8=", "mimeType": "audio/wav"},
                {"type": "resource", "resource": {
                    "uri": "https://example.com/out/report.pdf?key=1", "blob": "aGk="}},
                {"type": "audio", "data": "not base64!", "mimeType": "audio/wav"},
            ]}),
        );
        let files: Vec<_> = result
            .files
            .iter()
            .map(|f| (f.name.as_str(), f.mime_type.as_str(), f.bytes.as_slice()))
            .collect();
        assert_eq!(
            files,
            [
                ("audio", "audio/wav", &[0u8, 255][..]),
                ("report.pdf", "application/octet-stream", b"hi"),
            ]
        );
        assert!(result.text().contains("audio content omitted"));
    }

    #[test]
    fn embedded_text_counts_toward_the_text_cap() {
        let half = "x".repeat(MAX_TEXT_BYTES_PER_CALL / 2 + 1);
        let resource = json!({"type": "resource", "resource": {"uri": "a:b", "text": half}});
        let text = text_of(json!({"content": [resource, resource, resource]}));
        assert!(text.len() < MAX_TEXT_BYTES_PER_CALL + 256);
        assert!(text.ends_with("remainder dropped]"));
    }

    #[test]
    fn oversized_text_result_is_capped_with_marker() {
        // One giant block + one that would follow it: the giant is cut at the
        // budget, a loud marker is appended, and later text is dropped.
        let giant = "x".repeat(MAX_TEXT_BYTES_PER_CALL + 1024);
        let blocks = vec![
            json!({ "type": "text", "text": giant }),
            json!({ "type": "text", "text": "after" }),
        ];
        let content = content(&blocks);
        let total: usize = content
            .iter()
            .filter_map(|c| c.as_text())
            .map(|t| t.len())
            .sum();
        assert!(
            total < MAX_TEXT_BYTES_PER_CALL + 256,
            "retained text must stay near the cap, got {total}"
        );
        assert!(
            content
                .iter()
                .filter_map(|c| c.as_text())
                .any(|t| t.contains("MCP result capped")),
            "cap marker present"
        );
        assert!(
            !content
                .iter()
                .filter_map(|c| c.as_text())
                .any(|t| t == "after"),
            "text after the cap is dropped"
        );
    }

    #[test]
    fn text_blocks_map_to_text_content() {
        let blocks = vec![
            json!({ "type": "text", "text": "hello" }),
            json!({ "type": "text", "text": "world" }),
        ];
        let content = content(&blocks);
        assert_eq!(content.len(), 2);
        assert_eq!(content[0].as_text(), Some("hello"));
        assert_eq!(content[1].as_text(), Some("\nworld"));
    }

    #[test]
    fn image_block_is_preserved_as_image_content() {
        // OCEAN-48: image results must reach the model as a real image, not a
        // dropped placeholder.
        let blocks = vec![json!({
            "type": "image",
            "data": "aGVsbG8=",
            "mimeType": "image/png"
        })];
        let content = content(&blocks);
        assert_eq!(content.len(), 1);
        match &content[0] {
            Content::Image { data, mime_type } => {
                assert_eq!(data, "aGVsbG8=");
                assert_eq!(mime_type, "image/png");
            }
            other => panic!("expected image content, got {other:?}"),
        }
    }

    #[test]
    fn image_without_mime_defaults_to_png() {
        let blocks = vec![json!({ "type": "image", "data": "Zm9v" })];
        let content = content(&blocks);
        match &content[0] {
            Content::Image { mime_type, .. } => assert_eq!(mime_type, "image/png"),
            other => panic!("expected image content, got {other:?}"),
        }
    }

    #[test]
    fn malformed_image_block_becomes_a_placeholder() {
        // Missing `data` → can't build an image; leave a breadcrumb, don't drop
        // silently.
        let blocks = vec![json!({ "type": "image", "mimeType": "image/png" })];
        let content = content(&blocks);
        assert_eq!(content.len(), 1);
        assert!(content[0]
            .as_text()
            .unwrap()
            .contains("image content omitted"));
    }

    #[test]
    fn unsupported_block_is_logged_placeholder_not_dropped() {
        // OCEAN-48: a clear placeholder rather than silently dropping output.
        let blocks = vec![
            json!({ "type": "video", "data": "...", "mimeType": "video/mp4" }),
            json!({ "type": "text", "text": "caption" }),
        ];
        let content = content(&blocks);
        assert_eq!(content.len(), 2);
        assert!(content[0]
            .as_text()
            .unwrap()
            .contains("video content omitted"));
        assert_eq!(content[1].as_text(), Some("\ncaption"));
    }

    #[test]
    fn call_result_text_accessor_takes_only_text() {
        let res = McpCallResult {
            content: vec![
                Content::text("a"),
                Content::Image {
                    data: "x".into(),
                    mime_type: "image/png".into(),
                },
                Content::text("\nb"),
            ],
            files: Vec::new(),
            is_error: false,
        };
        assert_eq!(res.text(), "a\nb");
    }
}
