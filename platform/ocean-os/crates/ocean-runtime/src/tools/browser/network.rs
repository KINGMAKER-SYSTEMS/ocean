//! Network **capture** tools. Where `browser_network` only sees resource timings
//! after the fact, these keep what the tabs request while a capture runs: the
//! agent starts it, lists the requests and reads the text or JSON of an answer.

use async_trait::async_trait;
use serde_json::{json, Value};

#[cfg(feature = "legacy-chromium")]
use super::active_result;
use super::BrowserToolCtx;
use crate::types::{AgentTool, AgentToolResult};

/// Start keeping the requests of all tabs.
pub struct BrowserCaptureNetworkTool {
    pub ctx: BrowserToolCtx,
}

#[async_trait]
impl AgentTool for BrowserCaptureNetworkTool {
    fn name(&self) -> &str {
        "browser_capture_network"
    }
    fn description(&self) -> &str {
        "Start capturing the requests of every tab, with the text and JSON they \
         bring back. Call this BEFORE navigating or triggering the action whose API \
         traffic you want, then use browser_captured_requests and \
         browser_response_body. The best way to read data that a page loads. \
         Starting again begins an empty capture."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "limit": { "type": "integer", "description": "How many requests to keep, 1000 at most (default 200)" }
            }
        })
    }
    fn requires_permission(&self) -> bool {
        // It listens to all tabs, and some of the shared browser are a person's.
        self.ctx.is_shared()
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        #[cfg(feature = "legacy-chromium")]
        {
            let cap = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(200) as usize;
            let browser = self.ctx.lazy.get().await?;
            let capture = browser.start_netcap(cap).await.map_err(|e| e.to_string())?;
            let captures = &self.ctx.lazy.inner.captures;
            captures.begun(self.ctx.chat.as_deref(), capture);
            Ok(active_result("network capture started in every tab"))
        }
        #[cfg(not(feature = "legacy-chromium"))]
        {
            let _ = args;
            Err(super::browser_host_unavailable())
        }
    }
}

/// List the captured requests without their bodies.
pub struct BrowserCapturedRequestsTool {
    pub ctx: BrowserToolCtx,
}

#[async_trait]
impl AgentTool for BrowserCapturedRequestsTool {
    fn name(&self) -> &str {
        "browser_captured_requests"
    }
    fn description(&self) -> &str {
        "List the requests since browser_capture_network: tab, method, url, status, \
         bytes, state (loading, finished, failed) and `body`, where `kept` means that \
         browser_response_body can read it. `dropped` counts older requests that were \
         let go; `started_after_load` names tabs whose page was there before the \
         capture, so reload those to see what they request."
    }
    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }
    fn requires_permission(&self) -> bool {
        false
    }
    async fn execute(&self, _id: &str, _args: Value) -> Result<AgentToolResult, String> {
        #[cfg(feature = "legacy-chromium")]
        {
            let list = self.ctx.lazy.get().await?.captured_requests().await;
            let list = list.map_err(|e| e.to_string())?;
            // Exempt from BrowserActivity: this reads a list in memory.
            Ok(AgentToolResult::text(
                serde_json::to_string(&list).map_err(|e| e.to_string())?,
            ))
        }
        #[cfg(not(feature = "legacy-chromium"))]
        {
            Err(super::browser_host_unavailable())
        }
    }
}

/// Read the body that a captured request brought back.
pub struct BrowserResponseBodyTool {
    pub ctx: BrowserToolCtx,
}

#[async_trait]
impl AgentTool for BrowserResponseBodyTool {
    fn name(&self) -> &str {
        "browser_response_body"
    }
    fn description(&self) -> &str {
        "Read the text or JSON that a captured request brought back, by request_id \
         from browser_captured_requests, also when its page or tab is gone. Bodies up \
         to 1 MB are kept."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "request_id": { "type": "string", "description": "request_id from browser_captured_requests" }
            },
            "required": ["request_id"]
        })
    }
    fn requires_permission(&self) -> bool {
        false
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        #[cfg(feature = "legacy-chromium")]
        {
            let request_id = args
                .get("request_id")
                .and_then(|v| v.as_str())
                .ok_or("missing 'request_id'")?;
            let body = self
                .ctx
                .lazy
                .get()
                .await?
                .response_body(request_id)
                .await
                .map_err(|e| e.to_string())?;
            // Exempt from BrowserActivity: the capture has it in memory.
            Ok(AgentToolResult::text(body))
        }
        #[cfg(not(feature = "legacy-chromium"))]
        {
            let _ = args;
            Err(super::browser_host_unavailable())
        }
    }
}
