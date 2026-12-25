//! Download tools: where the files go that the browser downloads, and which there
//! are. Downloads work from the browser's first page on.

use async_trait::async_trait;
use serde_json::{json, Value};

#[cfg(feature = "legacy-chromium")]
use super::given;
use super::BrowserToolCtx;
use crate::types::{AgentTool, AgentToolResult};

/// How long a call waits for downloads that are still running.
#[cfg(feature = "legacy-chromium")]
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);

/// Choose where downloaded files are put.
pub struct BrowserEnableDownloadsTool {
    pub ctx: BrowserToolCtx,
}

#[async_trait]
impl AgentTool for BrowserEnableDownloadsTool {
    fn name(&self) -> &str {
        "browser_enable_downloads"
    }
    fn description(&self) -> &str {
        "Choose the folder for files that the browser downloads from now on. Only \
         needed for another folder than the usual one: downloads are always on, and \
         browser_downloads says where each file is."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "dir": { "type": "string", "description": "Absolute folder. Without it, files go to the usual folder again" }
            }
        })
    }
    fn requires_permission(&self) -> bool {
        true
    }
    async fn execute(&self, _id: &str, args: Value) -> Result<AgentToolResult, String> {
        #[cfg(feature = "legacy-chromium")]
        {
            let dir = given(&args, "dir").map(std::path::Path::new);
            let browser = self.ctx.lazy.get().await?;
            let folder = browser.set_download_dir(dir).await;
            // Exempt from BrowserActivity: this changes a setting in memory.
            Ok(AgentToolResult::text(
                match folder.map_err(|e| e.to_string())? {
                    Some(folder) => format!("downloads go to {}", folder.display()),
                    None => "downloads go where this browser always puts them".into(),
                },
            ))
        }
        #[cfg(not(feature = "legacy-chromium"))]
        {
            let _ = args;
            Err(super::browser_host_unavailable())
        }
    }
}

/// List the downloads with their state and path.
pub struct BrowserDownloadsTool {
    pub ctx: BrowserToolCtx,
}

#[async_trait]
impl AgentTool for BrowserDownloadsTool {
    fn name(&self) -> &str {
        "browser_downloads"
    }
    fn description(&self) -> &str {
        "List what this browser has downloaded: name, url, state (in_progress, \
         completed, canceled, failed) and, when the file is there, its `path`; \
         otherwise `problem` says why. `dropped` counts older ones that are no longer \
         listed. Waits up to 30 seconds for downloads that are \
         still running; call it again for longer ones, or when one that you just \
         started is not listed yet. In the shared browser each call can ask the \
         person first. Unless you chose `folder` yourself, it is Ocean's: copy a \
         file that is to stay, do not move it, for files older than seven days are \
         deleted there."
    }
    fn parameters(&self) -> Value {
        json!({ "type": "object", "properties": {} })
    }
    fn requires_permission(&self) -> bool {
        // The shared browser is a person's too, and so are files in this list.
        self.ctx.is_shared()
    }
    async fn execute(&self, _id: &str, _args: Value) -> Result<AgentToolResult, String> {
        #[cfg(feature = "legacy-chromium")]
        {
            let list = self.ctx.lazy.get().await?.download_list(PATIENCE).await;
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
