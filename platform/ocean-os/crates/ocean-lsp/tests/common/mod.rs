//! A project with the in-repo `fake_lsp` as its server, and calls as the loop makes them.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ocean_lsp::{LspTool, ServerDef, Servers};
use ocean_protocol::Content;
use ocean_runtime::AgentTool;
use serde_json::Value;
use tempfile::TempDir;

pub const HOUR: Duration = Duration::from_secs(3600);
/// What a server writes in the root of its project: its process id and some messages.
pub const RECEIPT: &str = "server.log";

pub const fn server(
    name: &'static str,
    args: &'static [&'static str],
    root_markers: &'static [&'static str],
) -> ServerDef {
    ServerDef {
        name,
        command: env!("CARGO_BIN_EXE_fake_lsp"),
        args,
        root_markers,
        extensions: &["rs"],
    }
}

pub static ONE: [ServerDef; 1] = [server("one", &["normal", RECEIPT], &["one.toml"])];

pub fn project() -> (TempDir, PathBuf) {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    std::fs::write(root.join("one.toml"), "").unwrap();
    std::fs::write(root.join("a.rs"), "fn foo() {}\n").unwrap();
    (folder, root)
}

pub fn tool(servers: &Arc<Servers>, root: &Path) -> LspTool {
    LspTool::among(servers.clone(), root.to_path_buf(), None)
}

/// A call as the loop makes it, with a yes to whatever it asks.
pub async fn call(tool: &LspTool, args: Value) -> (Option<String>, Result<String, String>) {
    let asked = tool.permission_for(&args);
    let answer = tool.execute("id", args).await;
    let text = |content: &Content| content.as_text().unwrap().to_owned();
    (asked, answer.map(|answer| text(&answer.content[0])))
}

pub fn receipt(root: &Path) -> Vec<String> {
    let log = std::fs::read_to_string(root.join(RECEIPT)).unwrap_or_default();
    log.lines().map(str::to_owned).collect()
}
