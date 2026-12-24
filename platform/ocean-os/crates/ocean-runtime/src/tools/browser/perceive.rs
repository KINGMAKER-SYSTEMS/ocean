use async_trait::async_trait;
#[cfg(feature = "legacy-chromium")]
use ocean_protocol::Content;
use serde_json::{json, Value};

#[cfg(feature = "legacy-chromium")]
use super::active_result;
use super::BrowserToolCtx;
#[cfg(feature = "legacy-chromium")]
use crate::agent_loop::MAX_TOOL_RESULT_IMAGE_BYTES;
#[cfg(feature = "legacy-chromium")]
use crate::types::ToolSideEffect;
use crate::types::{AgentTool, AgentToolResult};

pub struct BrowserReadPageTool {
    pub ctx: BrowserToolCtx,
}

#[async_trait]
impl AgentTool for BrowserReadPageTool {
    fn name(&self) -> &str {
        "browser_read_page"
    }
    fn description(&self) -> &str {
        "Read the current page and its frames: title, URL, interactive elements (each with a `ref` for browser_click; `on_screen: false` marks those to scroll to, which a click does itself) and text. Cheap and precise — prefer this before screenshotting. A long page comes in parts sized to the model: `truncated` says how much there is, and `next` is the `from` that goes on in the same reading. To look something up use `find` instead of reading on. `frames` counts the frames and those not read; the text names each. If `visual_hint` is true, follow up with browser_screenshot."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "from": { "type": "string", "description": "The `next` of an earlier answer. Without it the page is read anew, which ends the refs of the reading before" },
                "find": { "type": "string", "description": "Return only the elements and places in the text with these words, in any case. Repeat it when you go on with `from`" }
            }
        })
    }
    fn requires_permission(&self) -> bool {
        // Read-only perception; never mutates page state.
        false
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        #[cfg(feature = "legacy-chromium")]
        {
            // Models fill an optional field that they do not need with "".
            let given = |name| {
                let value = args.get(name).and_then(Value::as_str);
                value.filter(|value| !value.trim().is_empty())
            };
            let request = ocean_browser::ReadRequest {
                from: given("from"),
                find: given("find"),
            };
            let budget = ocean_browser::read_budget(self.ctx.context_window);
            let read = self
                .ctx
                .lazy
                .get()
                .await?
                .read_page(&budget, request)
                .await
                .map_err(|e| e.to_string())?;
            let body = serde_json::to_string(&read).map_err(|e| e.to_string())?;
            Ok(active_result(body))
        }
        #[cfg(not(feature = "legacy-chromium"))]
        {
            let _ = args;
            Err(super::browser_host_unavailable())
        }
    }
}

pub struct BrowserScreenshotTool {
    pub ctx: BrowserToolCtx,
}

#[async_trait]
impl AgentTool for BrowserScreenshotTool {
    fn name(&self) -> &str {
        "browser_screenshot"
    }
    fn description(&self) -> &str {
        "Capture a JPEG screenshot of the current page. Use for visual pages (canvas/video/maps) or when browser_read_page is insufficient. Pair with browser_click x/y to act on what you see."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "full_page": { "type": "boolean", "default": false } }
        })
    }
    fn requires_permission(&self) -> bool {
        // Read-only perception; never mutates page state.
        false
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        #[cfg(feature = "legacy-chromium")]
        {
            let full = args
                .get("full_page")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let shot = self
                .ctx
                .lazy
                .get()
                .await?
                .screenshot(full, MAX_TOOL_RESULT_IMAGE_BYTES)
                .await
                .map_err(|e| e.to_string())?;
            Ok(AgentToolResult {
                content: vec![
                    // Say how to turn a point in the image into a click.
                    Content::text(format!(
                        "screenshot: {}x{} of a {}x{} area. browser_click takes CSS pixels: \
                         multiply image x and y by {:.3}.",
                        shot.width,
                        shot.height,
                        shot.css_width,
                        shot.css_height,
                        shot.css_width / f64::from(shot.width.max(1)),
                    )),
                    Content::Image {
                        data: shot.data,
                        mime_type: "image/jpeg".to_string(),
                    },
                ],
                details: Value::Null,
                terminate: false,
                side_effects: vec![ToolSideEffect::BrowserActivity { active: true }],
                ..Default::default()
            })
        }
        #[cfg(not(feature = "legacy-chromium"))]
        {
            let _ = args;
            Err(super::browser_host_unavailable())
        }
    }
}
