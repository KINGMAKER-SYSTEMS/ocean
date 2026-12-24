use async_trait::async_trait;
use serde_json::{json, Value};

#[cfg(feature = "legacy-chromium")]
use super::delta::{page_state, result_with_delta};
use super::BrowserToolCtx;
use crate::types::{AgentTool, AgentToolResult};

pub struct BrowserClickTool {
    pub ctx: BrowserToolCtx,
}

#[async_trait]
impl AgentTool for BrowserClickTool {
    fn name(&self) -> &str {
        "browser_click"
    }
    fn description(&self) -> &str {
        "Click an element. Provide `ref` (a selector from browser_read_page) for precise clicks, also in frames and off the screen, OR `x`/`y` viewport coordinates for visual pages."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "ref": { "type": "string", "description": "CSS selector from browser_read_page" },
                "x": { "type": "number" },
                "y": { "type": "number" },
                "tab": super::tab_parameter()
            }
        })
    }
    fn requires_permission(&self) -> bool {
        true
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        #[cfg(feature = "legacy-chromium")]
        {
            if let Some(r) = args.get("ref").and_then(|v| v.as_str()) {
                let browser = self.ctx.page(&args).await?;
                let before = page_state(&browser, Some(r)).await;
                browser.click_selector(r).await.map_err(|e| e.to_string())?;
                Ok(result_with_delta(&browser, Some(r), before, format!("clicked {r}")).await)
            } else if let (Some(x), Some(y)) = (
                args.get("x").and_then(|v| v.as_f64()),
                args.get("y").and_then(|v| v.as_f64()),
            ) {
                let browser = self.ctx.page(&args).await?;
                let before = page_state(&browser, None).await;
                browser.click_xy(x, y).await.map_err(|e| e.to_string())?;
                Ok(result_with_delta(&browser, None, before, format!("clicked ({x},{y})")).await)
            } else {
                Err("provide either 'ref' or both 'x' and 'y'".to_string())
            }
        }
        #[cfg(not(feature = "legacy-chromium"))]
        {
            let _ = args;
            Err(super::browser_host_unavailable())
        }
    }
}

pub struct BrowserTypeTool {
    pub ctx: BrowserToolCtx,
}

#[async_trait]
impl AgentTool for BrowserTypeTool {
    fn name(&self) -> &str {
        "browser_type"
    }
    fn description(&self) -> &str {
        "Type text into the currently focused element (real keystrokes). Click an input first."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "text": { "type": "string" }, "tab": super::tab_parameter() },
            "required": ["text"]
        })
    }
    fn requires_permission(&self) -> bool {
        true
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        #[cfg(feature = "legacy-chromium")]
        {
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or("missing 'text'")?;
            let browser = self.ctx.page(&args).await?;
            let before = page_state(&browser, None).await;
            browser.type_text(text).await.map_err(|e| e.to_string())?;
            let done = format!("typed {} chars", text.len());
            Ok(result_with_delta(&browser, None, before, done).await)
        }
        #[cfg(not(feature = "legacy-chromium"))]
        {
            let _ = args;
            Err(super::browser_host_unavailable())
        }
    }
}

pub struct BrowserKeyTool {
    pub ctx: BrowserToolCtx,
}

#[async_trait]
impl AgentTool for BrowserKeyTool {
    fn name(&self) -> &str {
        "browser_key"
    }
    fn description(&self) -> &str {
        "Press a key or combo: 'Enter', 'Tab', 'Escape', 'ArrowDown', 'Ctrl+A', 'Cmd+Shift+T'. \
         Names are not case-sensitive. To type text use browser_type."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "key": { "type": "string" }, "tab": super::tab_parameter() },
            "required": ["key"]
        })
    }
    fn requires_permission(&self) -> bool {
        true
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        #[cfg(feature = "legacy-chromium")]
        {
            let key = args
                .get("key")
                .and_then(|v| v.as_str())
                .ok_or("missing 'key'")?;
            let browser = self.ctx.page(&args).await?;
            let before = page_state(&browser, None).await;
            browser.press_key(key).await.map_err(|e| e.to_string())?;
            Ok(result_with_delta(&browser, None, before, format!("pressed {key}")).await)
        }
        #[cfg(not(feature = "legacy-chromium"))]
        {
            let _ = args;
            Err(super::browser_host_unavailable())
        }
    }
}

pub struct BrowserScrollTool {
    pub ctx: BrowserToolCtx,
}

#[async_trait]
impl AgentTool for BrowserScrollTool {
    fn name(&self) -> &str {
        "browser_scroll"
    }
    fn description(&self) -> &str {
        "Scroll the page by a pixel delta (dx, dy). Positive dy scrolls down."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "dx": { "type": "number", "default": 0 },
                "dy": { "type": "number", "default": 600 },
                "tab": super::tab_parameter()
            }
        })
    }
    fn requires_permission(&self) -> bool {
        false
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        #[cfg(feature = "legacy-chromium")]
        {
            let dx = args.get("dx").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let dy = args.get("dy").and_then(|v| v.as_f64()).unwrap_or(600.0);
            let browser = self.ctx.page_to_read(&args).await?;
            let before = page_state(&browser, None).await;
            browser.scroll_by(dx, dy).await.map_err(|e| e.to_string())?;
            Ok(result_with_delta(&browser, None, before, format!("scrolled ({dx},{dy})")).await)
        }
        #[cfg(not(feature = "legacy-chromium"))]
        {
            let _ = args;
            Err(super::browser_host_unavailable())
        }
    }
}
